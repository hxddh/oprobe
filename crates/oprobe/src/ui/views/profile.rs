//! Profile: one run (`App::show`): the verdict, the key numbers, where the time went (and per
//! verb), the findings with their remedy path, the chart of their evidence and their example
//! operations, the request waterfall of the slowest operations, the timeline (goodput over the
//! attempted rate, the intervals with throttled responses or failures shaded, quantiles muted
//! where too few operations back them, throughput, requests, the problems per second on their
//! own axis, in flight), the latency distribution as a tail plot, the heatmap and the
//! connections.
//!
//! The timeline charts and the heatmap share one time cursor and one selected range
//! ([`TimeLink`]): a drag selects a range, and the key numbers, the requests by API, the verbs,
//! the distribution and the slowest operations then show that range, recomputed from the trace
//! rows in core (`report::range`). Escape, a double-click or Clear drops it. Drill-downs (a
//! finding's examples, a heatmap cell, an API) show nothing until asked.

use std::rc::Rc;

use nsh_base::{button, theme};
use nsh_core::prelude::*;

use super::evidence;
use super::insight;
use super::shell::{Pane, fill, idle, page, veiled};
use crate::report::evidence::{Of, Query};
use crate::report::view::ThroughputChart;
use crate::ui::chart::{TimeLink, chart, linked_chart};
use crate::ui::data::{self, FindingRow, ProfileModel, RangeModel, VerbRow, Waterfall};
use crate::ui::fmt;
use crate::ui::heatmap::{Cell, heatmap};
use crate::ui::i18n::{finding_title, stage as stage_name, tr, tr_dyn, trf};
use crate::ui::kit::{
    self, Col, Kind, Tone, badge, body, btn, caption, empty, meter, mono, prop, section, small,
    stage_token, strong, swatch, tile, tile_row, token,
};
use crate::ui::plots;
use crate::ui::store::{Store, store};

pub fn profile() -> impl IntoElement {
    let s = store();
    let pane = computed(move || {
        Pane::of(
            s.current.with(|c| c.is_some()),
            s.loading.get(),
            s.veil.get(),
        )
    });
    let open = Opened::new();
    dynamic(move || {
        let (cur, pane) = (s.current.get(), pane.get());
        let measuring = cur.is_none() && s.running();
        untracked(|| match cur {
            Some(m) => {
                open.follow(&m.id);
                veiled(s, page(content(s, m, open))).into_element()
            }
            None => idle(pane, move || {
                if measuring {
                    empty(tr("profile.measuring"), tr("profile.measuring_hint"))
                } else {
                    empty(tr("profile.none"), tr("profile.none_hint"))
                }
            })
            .into_element(),
        })
    })
}

pub fn verdict_badge(v: crate::model::VerdictLevel) -> View {
    badge(
        tr_dyn(&format!("verdict.{}", v.as_str())).unwrap_or(v.as_str()),
        move || Tone::of_verdict(v),
    )
}

/// What the Profile's linked parts share: the time link, the selected range recomputed, and the
/// verb the timeline is filtered to (0: every verb, `i + 1`: `timeline_verbs[i]`).
#[derive(Clone, Copy)]
struct Ctx {
    link: TimeLink,
    range: Signal<Option<Rc<RangeModel>>>,
    verb: Signal<usize>,
}

/// Which of the page's disclosures are open, kept while the page is rebuilt for the same run
/// (its rows land after its report painted it) and closed for another run.
#[derive(Clone, Copy)]
struct Opened {
    run: Signal<String>,
    rows: Signal<bool>,
    conns: Signal<bool>,
    load: Signal<bool>,
    details: Signal<bool>,
    setup: Signal<bool>,
}

impl Opened {
    fn new() -> Self {
        Opened {
            run: signal(String::new()),
            rows: signal(false),
            conns: signal(false),
            load: signal(false),
            details: signal(false),
            setup: signal(false),
        }
    }

    fn follow(self, run: &str) {
        if self.run.with(|r| r != run) {
            batch(|| {
                self.run.set(run.to_owned());
                self.rows.set(false);
                self.conns.set(false);
                self.load.set(false);
                self.details.set(false);
                self.setup.set(false);
            });
        }
    }
}

fn content(s: Store, m: Rc<ProfileModel>, open: Opened) -> View {
    let link = TimeLink::new();
    // A range is recomputed from every row of the run, off the UI thread: the task of a range
    // the drag has moved past ends with the effect run that started it.
    let range = signal(None::<Rc<RangeModel>>);
    let rows = m.has_rows().then(|| m.rows.0.clone());
    effect(move || {
        let Some((a, b)) = link.range.get() else {
            range.set(None);
            return;
        };
        let Some(rows) = rows.clone() else {
            return;
        };
        spawn(async move {
            if let Some(r) = crate::ui::jobs::off_thread(move || data::range_of(&rows, a, b)).await
            {
                range.set(Some(Rc::new(r)));
            }
        });
    });
    let cx = Ctx {
        link,
        range,
        verb: signal(0usize),
    };
    // Escape drops the selected range (and goes on to whatever else listens).
    on_key_with(
        "escape",
        KeyOptions {
            pass_through: true,
            ..Default::default()
        },
        move |_| {
            if link.range.get_untracked().is_some() || link.drag.get_untracked().is_some() {
                link.clear();
            }
        },
    );
    let mut v = view()
        .test_id("profile")
        .child(head(s, &m))
        .child(case_strip(s, &m))
        .child(trust_notice(&m))
        .child(range_bar(&m, cx))
        .child(tiles(&m, cx))
        .child(findings(s, &m, cx))
        .child(units(&m, cx))
        .child(time_went(&m, cx))
        .child(verbs_section(&m, cx))
        .child(requests(&m, cx))
        .child(
            (!m.retry.quiet() || m.retry.absent_ops_count > 0 || m.capacity.is_some())
                .then(|| retries(&m, cx)),
        );
    if !m.slowest.is_empty() {
        v = v.child(slowest_section(&m, cx));
    }
    if m.has_rows() {
        v = v.child(rows_section(&m, cx, open.rows));
    }
    let m2 = m.clone();
    let m3 = m.clone();
    v.child(timeline(&m, cx))
        .child(distribution(&m, cx))
        .child(heat_section(&m, cx))
        .child(if quiet_conns(&m) {
            // A clean run with no failed dial: Connections waits behind a disclosure (9.9 O6).
            let m4 = m.clone();
            kit::disclosure(
                tr("profile.connections"),
                "connections-quiet",
                open.conns,
                move || conns(&m4, cx),
            )
        } else {
            conns(&m, cx)
        })
        .child(load(&m, cx, open))
        .child(traffic(&m, cx))
        .child(kit::disclosure(
            tr("profile.details"),
            "details",
            open.details,
            move || details(&m2, cx),
        ))
        .child(kit::disclosure(
            tr("profile.setup"),
            "setup",
            open.setup,
            move || setup(&m3),
        ))
        .child((!m.warnings.is_empty()).then(|| {
            section(tr("profile.warnings")).children(
                m.warnings
                    .iter()
                    .map(|w| small(crate::ui::i18n::core_text(w)).selectable(true)),
            )
        }))
}

/// The selected range: what it is, how far to trust it, and Clear.
fn range_bar(m: &ProfileModel, cx: Ctx) -> Option<View> {
    if m.rows_pending {
        return Some(view().child(small(tr("profile.rows_pending")).test_id("rows-pending")));
    }
    if !m.has_rows() {
        return None;
    }
    Some(view().child(dynamic(move || {
        let r = cx.range.get();
        untracked(|| match r {
            None => small(tr("range.hint")).test_id("range-hint").into_element(),
            Some(r) => {
                let v = &r.view;
                kit::panel()
                    .px_3()
                    .py_2()
                    .gap_1()
                    .test_id("range-bar")
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                strong(fill(
                                    "range.title",
                                    &[&fmt::clock_s(v.since_s), &fmt::clock_s(v.until_s)],
                                ))
                                .flex_1()
                                .min_w(px(0.0)),
                            )
                            .child(
                                btn(tr("range.clear"), || Kind::Plain, move || cx.link.clear())
                                    .test_id("range-clear"),
                            ),
                    )
                    .child(v.sampled.then(|| {
                        small(fill("range.sampled", &[&fmt::ratio(v.kept_ratio)]))
                            .test_id("range-sampled")
                    }))
                    .child(v.is_empty().then(|| small(tr("range.empty"))))
                    .into_element()
            }
        })
    })))
}

/// What makes the numbers less certain, up front.
fn trust_notice(m: &ProfileModel) -> Option<View> {
    let t = &m.trust;
    if !t.concerns() {
        return None;
    }
    let mut lines = Vec::new();
    if t.client_saturated {
        let cpu = t.cpu_ratio.map(fmt::ratio).unwrap_or_else(|| "—".into());
        let lag = t
            .sched_lag_p99_ms
            .map(fmt::dur_ms)
            .unwrap_or_else(|| "—".into());
        // W4 (11.0): a lagging scheduler with CPU to spare is not saturation.
        if t.cpu_ratio.is_some_and(|c| c < 0.85) {
            lines.push(fill("trust.lagged", &[&lag, &cpu]));
        } else {
            lines.push(fill("trust.saturated", &[&cpu, &lag]));
        }
    }
    if let Some(p) = &t.partial {
        lines.push(fill("trust.partial", &[&crate::ui::i18n::core_text(p)]));
    }
    if let Some(mr) = t.missed_arrivals_ratio.filter(|m| *m > 0.01) {
        lines.push(fill("trust.missed", &[&fmt::ratio(mr)]));
    }
    if t.ops_count < 100 {
        lines.push(fill("trust.few", &[&t.ops_count]));
    }
    if t.corrupted_count > 0 {
        lines.push(fill(
            "trust.corrupted",
            &[
                &fmt::count(t.corrupted_count),
                &fmt::count(t.verified_count),
            ],
        ));
    }
    if !t.breaches.is_empty() {
        lines.push(fill(
            "trust.breaches",
            &[&t.breaches
                .iter()
                .map(|b| crate::ui::i18n::core_text(b))
                .collect::<Vec<_>>()
                .join("; ")],
        ));
    }
    Some(
        kit::panel()
            .p_3()
            .gap_1()
            .test_id("trust-notice")
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(kit::dot(|| Tone::Warn))
                    .child(strong(tr("trust.title"))),
            )
            .children(lines.into_iter().map(|l| small(l).selectable(true))),
    )
}

/// The headline in the app's language: core's sentence in English; in Chinese, the titles of
/// the run's findings (core's sentence is English, 9.x defect 7).
fn headline(m: &ProfileModel) -> String {
    use crate::ui::i18n::{Lang, current};
    if current() != Lang::Zh {
        return m.headline.clone();
    }
    let unsteady = m.rows.0.report.verdict.unsteady.as_ref().map(|u| {
        let s = |v: f64| format!("{v:.1}");
        let (slow, rest) = (fmt::dur_ms(u.slow_ms), fmt::dur_ms(u.rest_ms));
        if u.rising {
            trf("headline.rising", &[&slow, &s(u.from_s), &rest])
        } else {
            trf(
                "headline.unsteady",
                &[&s(u.from_s), &s(u.to_s), &slow, &rest],
            )
        }
    });
    if m.findings.is_empty() {
        return match unsteady {
            Some(u) => trf("headline.unexplained", &[&u]),
            None if crate::report::view::load_not_varied(&m.rows.0.report) => {
                tr("headline.steady").to_owned()
            }
            None => tr("headline.clean").to_owned(),
        };
    }
    let titles = m
        .findings
        .iter()
        .take(3)
        .map(|f| finding_title(&f.code))
        .collect::<Vec<_>>()
        .join("；");
    match unsteady {
        Some(u) => trf("headline.also", &[&titles, &u]),
        None => titles,
    }
}

/// The verdict and its one-line headline (the run's id and operator are the toolbar's title).
fn head(_s: Store, m: &ProfileModel) -> View {
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_3()
        .child(verdict_badge(m.verdict))
        .child(body(headline(m)).selectable(true).flex_1().min_w(px(0.0)))
}

/// The run's case (10.0 P4): where it stands, what that stands on, and its next step —
/// Verify for as long as a change is saved, and a production trace once it is verified.
fn case_strip(s: Store, m: &ProfileModel) -> Option<View> {
    use crate::app::{CaseState, Held};
    use crate::ui::kit::{Kind, btn};
    let c = m.case.as_ref()?;
    let pct = |r: f64| format!("{:+.1}%", r * 100.0);
    let rec = &c.record;
    let line = if let Some(o) = &rec.observed {
        use crate::analysis::change::ChangeVerdict;
        fill(
            match o.verdict {
                None => "case.observed_line",
                Some(ChangeVerdict::Improved) => "case.improved_line",
                Some(ChangeVerdict::Worse) => "case.worse_line",
                Some(_) => "case.unchanged_line",
            },
            &[&o.objective.label(), &pct(o.observed_ratio)],
        )
    } else if let Some(v) = &rec.verified {
        fill(
            match v.held {
                Held::Short => "case.short_line",
                Held::Unclear => "case.unclear_line",
                Held::Within | Held::Beyond => "case.verified_line",
            },
            &[&v.run_id, &pct(v.observed_ratio)],
        )
    } else if let Some(sv) = &rec.saved {
        fill("case.saved_line", &[&sv.to])
    } else {
        match c.state {
            CaseState::Found => fill(
                if m.rows.0.report.is_trace() {
                    "case.trace_line"
                } else {
                    "case.found_line"
                },
                &[&m.case_finding
                    .as_deref()
                    .map(finding_title)
                    .unwrap_or_default()],
            ),
            CaseState::Proved => match m
                .proves
                .iter()
                .find(|p| Some(&p.prove_id) == c.prove_id.as_ref())
            {
                // What it was worth, on the first page.
                Some(p) => fill(
                    "case.proved_by_line",
                    &[
                        &tr(super::proved::objective_key(p.objective)),
                        &pct(p.delta.0),
                        &pct(p.delta.1),
                        &pct(p.delta.2),
                    ],
                ),
                None => tr("case.proved_line").to_owned(),
            },
            _ => tr("case.not_holding_line").to_owned(),
        }
    };
    let key = match c.state {
        CaseState::Found => "case.found",
        CaseState::Proved => "case.proved",
        CaseState::NotHolding => "case.not_holding",
        CaseState::Saved => "case.saved",
        CaseState::Verified => "case.verified",
        CaseState::Observed => "case.observed",
    };
    // C6: what the verifying run and production observed against the prove's interval.
    let proved = rec
        .verified
        .as_ref()
        .map(|v| v.prove_id.as_str())
        .or(c.prove_id.as_deref());
    let promise = m
        .proves
        .iter()
        .find(|p| Some(p.prove_id.as_str()) == proved)
        .and_then(|p| {
            let (estimate, low, high) = p.delta;
            crate::report::charts::Promise::of(
                c,
                crate::report::charts::Interval {
                    estimate,
                    low,
                    high,
                },
            )
        })
        .map(crate::ui::forest::promise);
    let (id, proves) = (m.id.clone(), m.proves.clone());
    let next = case_next(m, c);
    let strip = dynamic(move || {
        // Proving: the sidebar says so, and so does this line, with the way to its progress.
        let proving = s
            .proving_run(&id)
            .then(|| s.proving_state.get())
            .flatten()
            .map(|st| st.prove_progress());
        let (id, line, next) = (id.clone(), line.clone(), next.clone());
        untracked(|| {
            let (key, line, button) = match proving {
                Some(progress) => (
                    "case.proving",
                    progress,
                    Some(
                        btn(
                            tr("case.show_proof"),
                            || Kind::Plain,
                            move || s.show_proof(&id),
                        )
                        .test_id("case-proof")
                        .into_element(),
                    ),
                ),
                None => (key, line, next.map(|n| n.button(s, &proves).into_element())),
            };
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_3()
                .test_id("case")
                .child(
                    small(fill("case.label", &[&tr(key)]))
                        .font_weight(FontWeight::SEMIBOLD)
                        .test_id("case-state"),
                )
                .child(
                    small(line)
                        .tabular_nums()
                        .selectable(true)
                        .flex_1()
                        .min_w(px(0.0)),
                )
                .child(button)
        })
    });
    Some(match promise {
        Some(p) => view().gap_1().child(strip).child(p),
        None => view().child(strip),
    })
}

/// The next step of a run's case: what its line asks for, on a button beside it.
#[derive(Clone)]
enum CaseNext {
    /// Prove the finding the case is about.
    Prove(String),
    /// A production trace: reproduce its workload, to prove on that run.
    Reproduce,
    /// Save the change this prove proved.
    Save(String),
    /// Run the saved operator on this workload.
    Verify,
}

fn case_next(m: &ProfileModel, c: &crate::app::Case) -> Option<CaseNext> {
    use crate::app::CaseState;
    if let Some(saved) = &c.record.saved {
        return saved.operator_ref.is_some().then_some(CaseNext::Verify);
    }
    match c.state {
        CaseState::Found if m.rows.0.report.is_trace() => Some(CaseNext::Reproduce),
        CaseState::Found => m.case_finding.clone().map(CaseNext::Prove),
        CaseState::Proved => m
            .proves
            .iter()
            .find(|p| Some(&p.prove_id) == c.prove_id.as_ref() && p.savable())
            .map(|p| CaseNext::Save(p.prove_id.clone())),
        _ => None,
    }
}

impl CaseNext {
    fn button(self, s: Store, proves: &[crate::ui::jobs::Proved]) -> impl IntoElement + use<> {
        use crate::ui::kit::{Kind, btn};
        let (label, id) = match &self {
            CaseNext::Prove(_) => ("case.prove", "case-prove"),
            CaseNext::Reproduce => ("operator.reproduce", "case-reproduce"),
            CaseNext::Save(_) => ("case.save", "case-save"),
            CaseNext::Verify => ("operator.run_saved", "case-verify"),
        };
        let proved = match &self {
            CaseNext::Save(id) => proves.iter().find(|p| p.prove_id == *id).cloned(),
            _ => None,
        };
        let busy = match &self {
            CaseNext::Prove(_) => Some(true),
            CaseNext::Reproduce | CaseNext::Verify => Some(false),
            CaseNext::Save(_) => None,
        };
        btn(
            tr(label),
            || Kind::Plain,
            move || match &self {
                CaseNext::Prove(code) => s.prove_remedy(code),
                CaseNext::Reproduce => s.reproduce(),
                CaseNext::Save(_) => {
                    if let Some(p) = &proved {
                        s.save_proven(p)
                    }
                }
                CaseNext::Verify => s.verify_saved(),
            },
        )
        // One prove and one run at a time.
        .disabled(move || match busy {
            Some(true) => s.proving(),
            Some(false) => s.running(),
            None => false,
        })
        .test_id(id)
    }
}

/// The key numbers: of the whole run, or of the selected range.
struct Numbers {
    goodput: f64,
    mib: f64,
    p50: f64,
    p99: f64,
    p999: f64,
    errors: f64,
    throttled: f64,
    counts: String,
    /// The percentiles are lower bounds (a range with arrivals that never started).
    at_least: bool,
    /// Its failures are attempts of retries the trace does not link.
    attempts: bool,
}

fn tiles(m: &ProfileModel, cx: Ctx) -> View {
    let whole = Numbers {
        goodput: m.good_ops_per_s,
        mib: m.mib_per_s,
        p50: m.p50_ms,
        p99: m.p99_ms,
        p999: m.p999_ms,
        errors: m.error_ratio,
        throttled: m.throttled_ratio,
        counts: fill(
            "metric.counts",
            &[
                &fmt::count(m.ops_count),
                &fmt::count(m.requests_count),
                &fmt::clock_s(m.window_s),
            ],
        ),
        at_least: false,
        attempts: crate::report::view::RetryView::of(&m.rows.0.report).attempts,
    };
    let whole = Rc::new(whole);
    view().test_id("tiles").child(dynamic(move || {
        let r = cx.range.get();
        let n = match &r {
            Some(r) => {
                let v = &r.view;
                Rc::new(Numbers {
                    goodput: v.goodput_ops_per_s,
                    mib: v.mib_per_s,
                    p50: v.p50_ms,
                    p99: v.p99_ms,
                    p999: v.p999_ms,
                    errors: v.error_ratio,
                    throttled: v.throttled_request_ratio,
                    counts: {
                        let counts = fill(
                            "range.counts",
                            &[
                                &fmt::count(v.ops_count),
                                &fmt::count(v.requests_count),
                                &fmt::clock_s(v.span_s()),
                            ],
                        );
                        if v.missed_arrivals_count > 0 {
                            let missed =
                                fill("range.missed", &[&fmt::count(v.missed_arrivals_count)]);
                            format!("{counts} · {missed}")
                        } else {
                            counts
                        }
                    },
                    at_least: v.latency_at_least,
                    attempts: whole.attempts,
                })
            }
            None => whole.clone(),
        };
        untracked(|| numbers_view(&n).into_element())
    }))
}

fn numbers_view(n: &Numbers) -> View {
    let t = |label: &'static str, v: String, tone: Tone| {
        tile(
            kit::term(caption(tr(label)).number_of_lines(1), label),
            tr(label),
            v.into(),
            move || tone,
        )
    };
    // A lower bound reads "≥ 1.20 s".
    let at_least = n.at_least;
    let pct = |ms: f64| {
        if at_least {
            format!("≥ {}", fmt::dur_ms(ms))
        } else {
            fmt::dur_ms(ms)
        }
    };
    view()
        .gap(px(6.0))
        .child(
            tile_row()
                .child(t(
                    "metric.goodput",
                    format!("{}/s", fmt::compact(n.goodput)),
                    Tone::Neutral,
                ))
                .child(t(
                    "metric.bandwidth",
                    format!("{} MiB/s", fmt::sig3(n.mib)),
                    Tone::Neutral,
                ))
                .child(t("metric.p50", pct(n.p50), Tone::Neutral))
                .child(t("metric.p99", pct(n.p99), Tone::Neutral))
                .child(t("metric.p999", pct(n.p999), Tone::Neutral))
                .child(t(
                    if n.attempts {
                        "metric.errors_of_attempts"
                    } else {
                        "metric.errors_of_ops"
                    },
                    fmt::ratio(n.errors),
                    if n.errors > 0.0 {
                        Tone::Crit
                    } else {
                        Tone::Neutral
                    },
                ))
                .child(t(
                    "metric.throttled_of_requests",
                    fmt::ratio(n.throttled),
                    if n.throttled > 0.0 {
                        Tone::Warn
                    } else {
                        Tone::Neutral
                    },
                )),
        )
        .child(
            small(n.counts.clone())
                .tabular_nums()
                .test_id("tile-counts"),
        )
}

/// The requests-by-API columns (the total's on a terminal wider, so `261 ms / 1.20 s` fits).
/// In a page `room` points wide that cannot show them all, those another place says too are left
/// out: errors and throttled (the status codes count them), then reuse (Connections), and the
/// total's bar. A terminal has no sideways wheel, so there the bytes, the first byte and at last
/// the status codes go too, which `oprobe show` prints in any width.
fn api_cols(room: f32) -> Vec<Col> {
    let mut cols = api_cols_all().to_vec();
    if kit::table_w(&cols) > room {
        cols.retain(|c| !matches!(c.heading, "col.errors" | "col.throttled" | "col.reused"));
    }
    if kit::table_w(&cols) > room
        && let Some(c) = cols.iter_mut().find(|c| c.heading == API_TOTAL)
    {
        c.width -= kit::CELL_BAR_W;
    }
    if kit::in_terminal() {
        for heading in ["col.bytes", "col.ttfb", "col.status"] {
            if kit::table_w(&cols) > room {
                cols.retain(|c| c.heading != heading);
            }
        }
    }
    cols
}

fn api_cols_all() -> [Col; 9] {
    let term = kit::in_terminal();
    [
        Col {
            heading: "col.api",
            width: 0.0,
            numeric: false,
        },
        Col {
            heading: "col.requests",
            width: if term { 72.0 } else { 60.0 },
            numeric: true,
        },
        Col {
            heading: "col.errors",
            width: 52.0,
            numeric: true,
        },
        Col {
            heading: "col.throttled",
            width: if term { 80.0 } else { 64.0 },
            numeric: true,
        },
        Col {
            heading: "col.status",
            width: if term { 168.0 } else { 128.0 },
            numeric: false,
        },
        Col {
            heading: "col.ttfb",
            width: if term { 144.0 } else { 112.0 },
            numeric: true,
        },
        Col {
            heading: API_TOTAL,
            width: api_total_w() + kit::CELL_BAR_W,
            numeric: true,
        },
        Col {
            heading: "col.bytes",
            width: if term { 152.0 } else { 128.0 },
            numeric: true,
        },
        Col {
            heading: "col.reused",
            width: 60.0,
            numeric: true,
        },
    ]
}

/// The total-latency column (its inline bar).
const API_TOTAL: &str = "col.total_p50_p99";

fn api_total_w() -> f32 {
    if kit::in_terminal() { 144.0 } else { 112.0 }
}

/// An API's status codes: its commonest answers and every error code (core's
/// `ApiRow::shown_status`).
fn status_line(a: &crate::report::view::ApiRow) -> String {
    a.shown_status()
        .iter()
        .map(|(c, n)| match *c {
            // An answer below 400: the code alone (the requests column counts them).
            1..400 => c.to_string(),
            0 => format!("— ×{}", fmt::count(*n)),
            _ => format!("{c} ×{}", fmt::count(*n)),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// How OpenDAL wrote: the part size it used (and why, when it is not what was asked) and the
/// parts it uploaded.
fn write_line(w: &crate::report::view::WritePathView) -> String {
    let mut parts = Vec::new();
    if w.write_chunk_bytes > 0 {
        let mut s = fill("write.part_size", &[&fmt::bytes(w.write_chunk_bytes)]);
        let mut why = Vec::new();
        if w.clamped {
            why.push(fill("write.asked", &[&fmt::bytes(w.requested_chunk_bytes)]));
        }
        if let (Some(a), Some(b)) = (w.service_min_part_bytes, w.service_max_part_bytes) {
            why.push(fill("write.service", &[&fmt::bytes(a), &fmt::bytes(b)]));
        }
        if !why.is_empty() {
            s += &format!(" ({})", why.join("; "));
        }
        parts.push(s);
    }
    if let Some(m) = w.part_mean_bytes {
        parts.push(fill(
            "write.parts",
            &[&fmt::count(w.parts_count), &fmt::bytes(m)],
        ));
    }
    if let Some(sk) = w.part_skew_ratio.filter(|x| *x >= 1.25) {
        parts.push(fill("write.skew", &[&fmt::sig3(sk)]));
    }
    if let Some(ms) = w.complete_p99_ms {
        parts.push(fill("write.complete", &[&fmt::dur_ms(ms)]));
    }
    parts.join(" · ")
}

/// The backend's requests by API (of the range when one is selected); clicking an API lists
/// its slowest requests, and clicking one of those shows its operation's waterfall.
fn requests(m: &Rc<ProfileModel>, cx: Ctx) -> Option<View> {
    if m.apis.is_empty() {
        return None;
    }
    let m = m.clone();
    let picked = signal(None::<String>);
    let cols = computed(move || api_cols(super::shell::page_w()));
    let writes = m
        .write_path
        .as_ref()
        .filter(|w| w.shown())
        .map(|w| prop(tr("write.path"), write_line(w)).test_id("write-path"));
    let lists = m.list_path.as_ref().map(|lp| {
        prop(
            tr("list.path"),
            fill(
                "list.summary",
                &[
                    &fmt::count(lp.pages_count),
                    &fmt::count(lp.list_ops_count),
                    &fmt::sig3(lp.pages_per_op),
                    &fmt::dur_ms(lp.page_p50_ms),
                    &fmt::dur_ms(lp.page_p99_ms),
                ],
            ),
        )
        .test_id("list-path")
    });
    Some(
        section(tr("profile.requests"))
            .test_id("requests")
            .child(writes)
            .child(lists)
            .child(m.has_rows().then(|| small(tr("drill.api_hint"))))
            .child(dynamic(move || {
                let r = cx.range.get();
                let cols = cols.get();
                let apis = r
                    .as_ref()
                    .map(|r| r.view.apis.clone())
                    .unwrap_or_else(|| m.apis.clone());
                let range = r.as_ref().map(|r| (r.view.since_s, r.view.until_s));
                let m = m.clone();
                untracked(move || {
                    let rows = apis
                        .iter()
                        .map(|a| {
                            let cells = [
                                a.api.clone(),
                                fmt::count(a.requests_count),
                                fmt::count(a.errors_count),
                                fmt::count(a.throttled_count),
                                status_line(a),
                                format!(
                                    "{} / {}",
                                    fmt::dur_ms(a.ttfb_p50_ms),
                                    fmt::dur_ms(a.ttfb_p99_ms)
                                ),
                                format!(
                                    "{} / {}",
                                    fmt::dur_ms(a.total_p50_ms),
                                    fmt::dur_ms(a.total_p99_ms)
                                ),
                                format!(
                                    "{} / {}",
                                    fmt::bytes(a.down_bytes),
                                    fmt::bytes(a.up_bytes)
                                ),
                                // Unknown is not 0 %: the operator's own HTTP client.
                                if m.conns.observed {
                                    fmt::ratio(a.reused_ratio)
                                } else {
                                    "–".to_owned()
                                },
                            ];
                            api_cols_all()
                                .iter()
                                .zip(cells)
                                .filter(|(c, _)| cols.iter().any(|k| k.heading == c.heading))
                                .map(|(_, t)| t)
                                .collect()
                        })
                        .collect();
                    let names: Vec<String> = apis.iter().map(|a| a.api.clone()).collect();
                    let names_sel = names.clone();
                    let names_press = names.clone();
                    let bars = api_bars(&apis, &cols);
                    let table = if m.has_rows() {
                        kit::pressable_table_bars(
                            &cols,
                            rows,
                            bars,
                            "api-row",
                            move || {
                                let cur = picked.get();
                                cur.and_then(|name| names_sel.iter().position(|n| n == &name))
                            },
                            move |i| {
                                let clicked = names_press.get(i).cloned();
                                picked.update(|p| *p = if *p == clicked { None } else { clicked });
                            },
                        )
                        .into_element()
                    } else {
                        kit::table_bars(&cols, rows, bars).into_element()
                    };
                    view()
                        .child(table)
                        .child(dynamic(move || {
                            let p = picked.get();
                            let m = m.clone();
                            let names = names.clone();
                            untracked(move || {
                                p.filter(|api| names.contains(api)).map(|api| {
                                    let q = Query {
                                        of: Of::Requests,
                                        kind: Some(api.clone()),
                                        range_s: range,
                                        ..Query::default()
                                    };
                                    let title = fill("drill.api", &[&api]);
                                    let close = move || picked.set(None);
                                    evidence::panel(&m, title, q, "api-drill", close)
                                })
                            })
                        }))
                        .into_element()
                })
            })),
    )
}

/// Each API's total p50 inside its p99, as a bar scaled to the slowest API's p99: the slow API
/// stands out without reading numbers.
fn api_bars(apis: &[crate::report::view::ApiRow], cols: &[Col]) -> Vec<Vec<Option<kit::CellBar>>> {
    let total = cols
        .iter()
        .position(|c| c.heading == API_TOTAL && c.width > api_total_w() + kit::CELL_BAR_W / 2.0);
    let top = apis.iter().map(|a| a.total_p99_ms).fold(0.0, f64::max);
    apis.iter()
        .map(|a| {
            let mut row = vec![None; cols.len()];
            if let Some(total) = total.filter(|_| top > 0.0) {
                row[total] = Some(kit::CellBar {
                    inner: a.total_p50_ms / top,
                    outer: a.total_p99_ms / top,
                    tok: "stage-server",
                });
            }
            row
        })
        .collect()
}

/// "Whole run" beside a section's heading while a range is selected: what it shows is not
/// recomputed for the range.
fn whole_run(cx: Ctx) -> impl IntoElement {
    dynamic(move || {
        let on = cx.range.get().is_some();
        untracked(|| on.then(|| small(tr("range.whole_run")).test_id("whole-run")))
    })
}

/// The capacity the run measured in one line: the limit model and its ceilings.
fn capacity_line(c: &crate::report::view::CapacityView) -> String {
    let mut parts = Vec::new();
    if !c.hypothesis.is_empty() {
        use crate::analysis::capacity::Confidence;
        let key = format!("hyp.{}", c.hypothesis.replace([' ', '-'], "_"));
        parts.push(format!(
            "{} ({})",
            tr_dyn(&key).unwrap_or(&c.hypothesis),
            tr(match c.confidence {
                Confidence::Low => "confidence.low",
                Confidence::Medium => "confidence.medium",
                Confidence::High => "confidence.high",
            })
        ));
    }
    if let Some(r) = c.rate_ceiling_requests_per_s {
        parts.push(fill("capacity.rate", &[&fmt::compact(r)]));
    }
    if let Some((e, lo, hi)) = c.inflight_ceiling {
        parts.push(fill(
            "capacity.inflight",
            &[&e.round(), &lo.round(), &hi.round()],
        ));
    }
    parts.join(" · ")
}

/// Retries and failures, and the capacity the run measured.
fn retries(m: &ProfileModel, cx: Ctx) -> View {
    let r = &m.retry;
    let n = fmt::count;
    section(tr("profile.retries"))
        .test_id("retries")
        .child(whole_run(cx))
        .child(
            m.capacity
                .as_ref()
                .map(|c| prop(tr("capacity.title"), capacity_line(c)).test_id("capacity")),
        )
        .child(prop(tr("retry.retries"), n(r.retries_count)))
        // An embedded trace without `retry_notify`: its retry count is not one.
        .child(
            r.unlinked
                .then(|| prop(tr("retry.unlinked"), tr("retry.unlinked_note"))),
        )
        .child((r.tail_cuts_count > 0).then(|| prop(tr("retry.tail_cuts"), n(r.tail_cuts_count))))
        .child(prop(tr("retry.backoff"), fmt::dur_ms(r.backoff_ms)))
        .child(r.mean_wait_ms().map(|w| {
            prop(
                tr("retry.mean_wait"),
                if r.waits_past_retry_after() {
                    format!("{} · {}", fmt::dur_ms(w), tr("retry.past_retry_after"))
                } else {
                    fmt::dur_ms(w)
                },
            )
        }))
        .child(prop(
            tr("retry.throttled"),
            format!(
                "429 ×{} · 503 ×{}",
                n(r.status_429_count),
                n(r.status_503_count)
            ),
        ))
        .child(
            (r.max_retry_after_ms > 0)
                .then(|| prop(tr("retry.after"), fmt::dur_ms(r.max_retry_after_ms as f64))),
        )
        .child(prop(
            tr("retry.errors"),
            fill(
                "retry.errors_split",
                &[
                    &n(r.server_errors_count),
                    &n(r.client_errors_count),
                    &n(r.network_errors_count),
                ],
            ),
        ))
        .child(prop(
            tr(if r.attempts {
                "ev.failed_attempts_count"
            } else {
                "retry.failed"
            }),
            n(r.failed_ops_count),
        ))
        .child((r.absent_ops_count > 0).then(|| prop(tr("retry.absent"), n(r.absent_ops_count))))
        .child((!r.classes.is_empty()).then(|| {
            prop(
                tr("retry.classes"),
                r.classes
                    .iter()
                    .take(4)
                    .map(|(c, k)| format!("{c} ×{}", n(*k)))
                    .collect::<Vec<_>>()
                    .join(" · "),
            )
        }))
}

/// The traffic in one line, always shown (the tables are in Details): the remotes and how
/// they answered, the bytes asked for against the bytes moved, the requests per operation.
fn traffic(m: &ProfileModel, cx: Ctx) -> Option<View> {
    let b = &m.bytes;
    let mut parts = Vec::new();
    if let Some(r) = m.spread.remotes_summary() {
        let range = |(lo, hi): (f64, f64)| {
            if (hi - lo).abs() < 1e-9 {
                fmt::dur_ms(hi)
            } else {
                format!("{}–{}", fmt::dur_ms(lo), fmt::dur_ms(hi))
            }
        };
        parts.push(fill(
            if r.remotes_count == 1 {
                "traffic.remote"
            } else {
                "traffic.remotes"
            },
            &[
                &fmt::count(r.remotes_count),
                &fmt::ratio(r.error_ratio),
                &range(r.p50_ms),
                &range(r.p99_ms),
            ],
        ));
    }
    if b.logical_read_bytes + b.backend_down_bytes > 0 {
        parts.push(fill(
            "traffic.read",
            &[
                &fmt::bytes(b.logical_read_bytes),
                &fmt::bytes(b.backend_down_bytes),
                &fmt::sig3(b.read_amplification_ratio),
            ],
        ));
    }
    if b.logical_write_bytes + b.backend_up_bytes > 0 {
        parts.push(fill(
            "traffic.write",
            &[
                &fmt::bytes(b.logical_write_bytes),
                &fmt::bytes(b.backend_up_bytes),
                &fmt::sig3(b.write_amplification_ratio),
            ],
        ));
    }
    if b.requests_per_op > 0.0 {
        parts.push(fill("traffic.per_op", &[&fmt::sig3(b.requests_per_op)]));
    }
    if parts.is_empty() {
        return None;
    }
    Some(
        section(tr("profile.traffic"))
            .test_id("traffic")
            .child(whole_run(cx))
            .child(
                small(parts.join(" · "))
                    .selectable(true)
                    .test_id("traffic-line"),
            ),
    )
}

/// Bytes, and where the traffic went (the hot keys of the range when one is selected).
fn details(m: &ProfileModel, cx: Ctx) -> View {
    let b = &m.bytes;
    // Bytes, sizes and prefixes are the whole run's (9.11 B4).
    let mut v = view().test_id("details-body").child(whole_run(cx)).child(
        view()
            .gap_1()
            .child(caption(tr("details.bytes")))
            .child(prop(
                tr("bytes.read"),
                format!(
                    "{} → {}",
                    fmt::bytes(b.logical_read_bytes),
                    fmt::bytes(b.backend_down_bytes)
                ),
            ))
            .child(prop(
                tr("bytes.write"),
                format!(
                    "{} → {}",
                    fmt::bytes(b.logical_write_bytes),
                    fmt::bytes(b.backend_up_bytes)
                ),
            ))
            .child((b.wire_rx_bytes + b.wire_tx_bytes > 0).then(|| {
                prop(
                    tr("bytes.wire"),
                    format!(
                        "{} / {}",
                        fmt::bytes(b.wire_rx_bytes),
                        fmt::bytes(b.wire_tx_bytes)
                    ),
                )
                .test_id("bytes-wire")
            }))
            .child(
                (b.cache_hit_bytes > 0)
                    .then(|| prop(tr("bytes.cache"), fmt::bytes(b.cache_hit_bytes))),
            )
            .child(m.cache.as_ref().map(|cv| {
                prop(
                    tr("cache.title"),
                    fill(
                        "cache.summary",
                        &[
                            &fmt::ratio(cv.hit_ratio),
                            &fmt::count(cv.hits_count),
                            &fmt::count(cv.lookups_count),
                            &fmt::dur_ms(cv.lookup_mean_ms),
                        ],
                    ),
                )
                .test_id("details-cache")
            }))
            .child(prop(
                tr("bytes.amplification"),
                fill(
                    "bytes.amplification_of",
                    &[
                        &fmt::sig3(b.read_amplification_ratio),
                        &fmt::sig3(b.overread_ratio),
                        &fmt::sig3(b.write_amplification_ratio),
                        &fmt::sig3(b.requests_per_op),
                    ],
                ),
            )),
    );
    let slices = |title: &'static str, id: &'static str, xs: &[crate::report::view::Slice]| {
        // Columns no slice fills (a hot key's errors and p99) are left out.
        let (has_thr, has_err, has_p99) = crate::report::view::SpreadView::columns(xs);
        let throttle_share = xs.iter().any(|x| x.throttle_share_ratio.is_some());
        let mut cols = vec![
            Col {
                heading: "col.key",
                width: 0.0,
                numeric: false,
            },
            Col {
                heading: "col.requests",
                width: 72.0,
                numeric: true,
            },
            Col {
                heading: "col.share",
                width: 64.0 + kit::CELL_BAR_W,
                numeric: true,
            },
        ];
        if has_thr {
            cols.push(Col {
                // Hot keys carry their share of all throttling; the other slices the share of
                // their own requests throttled.
                heading: if throttle_share {
                    "col.throttle_share"
                } else {
                    "col.throttled"
                },
                width: 120.0 + kit::CELL_BAR_W,
                numeric: true,
            });
        }
        if has_err {
            cols.push(Col {
                heading: "col.errors",
                width: 72.0,
                numeric: true,
            });
        }
        if has_p99 {
            cols.push(Col {
                heading: "col.p99",
                width: 72.0,
                numeric: true,
            });
        }
        let dash = || "—".to_owned();
        let rows = xs
            .iter()
            .map(|x| {
                let mut r = vec![
                    slice_label(x),
                    fmt::count(x.requests_count),
                    fmt::ratio(x.share_ratio),
                ];
                if has_thr {
                    r.push(
                        x.throttled_ratio
                            .or(x.throttle_share_ratio)
                            .map(fmt::ratio)
                            .unwrap_or_else(dash),
                    );
                }
                if has_err {
                    r.push(x.error_ratio.map(fmt::ratio).unwrap_or_else(dash));
                }
                if has_p99 {
                    r.push(x.p99_ms.map(fmt::dur_ms).unwrap_or_else(dash));
                }
                r
            })
            .collect();
        let bars = xs
            .iter()
            .map(|x| {
                let mut b = vec![
                    None,
                    None,
                    Some(kit::CellBar::share(x.share_ratio, "series-a")),
                ];
                if has_thr {
                    b.push(
                        x.throttled_ratio
                            .or(x.throttle_share_ratio)
                            .map(|r| kit::CellBar::share(r, "warn")),
                    );
                }
                b
            })
            .collect();
        view()
            .gap_1()
            .test_id(id)
            .child(caption(tr(title)))
            .child(kit::table_bars(&cols, rows, bars))
    };
    let sp = &m.spread;
    // 9.9 O1: a range's own hot keys (the run's were shown under it).
    let run_hot = sp.hot_keys.clone();
    v = v.child(dynamic(move || {
        let ranged = cx
            .range
            .get()
            .map(|r| crate::report::view::SpreadView::hot_key_slices(&r.view.hot_keys));
        let run_hot = run_hot.clone();
        untracked(move || {
            let xs = ranged.unwrap_or(run_hot);
            (!xs.is_empty()).then(|| slices("details.hot_keys", "hot-keys", &xs))
        })
    }));
    for (title, id, xs) in [
        ("details.labels", "labels", &sp.labels),
        ("details.sizes", "sizes", &sp.sizes),
        ("details.prefixes", "prefixes", &sp.prefixes),
        ("details.cold_warm", "cold-warm", &sp.cold_warm),
        ("details.remotes", "remotes", &sp.remotes),
    ] {
        if !xs.is_empty() {
            v = v.child(slices(title, id, xs));
        }
    }
    v
}

/// A traffic slice's key for people: the view model's label (size buckets as ranges), first
/// read / re-read in the app's language.
fn slice_label(x: &crate::report::view::Slice) -> String {
    tr_dyn(&format!("slice.{}", x.key))
        .filter(|_| matches!(x.key.as_str(), "cold" | "warm"))
        .map(str::to_owned)
        .unwrap_or_else(|| x.label.clone())
}

/// How the run was set up, and the command that runs it again.
fn setup(m: &ProfileModel) -> View {
    let s = store();
    let st = &m.setup;
    let t = &m.trust;
    let cmd = st.command.clone();
    view()
        .gap_1()
        .test_id("setup-body")
        .child(prop(tr("setup.target"), st.target.clone()))
        .child(st.endpoint.clone().map(|e| prop(tr("setup.endpoint"), e)))
        .child(prop(tr("setup.workload"), st.preset.clone()))
        .child(prop(
            tr("setup.load"),
            match st.rate_per_s {
                Some(r) => fill("setup.open_loop", &[&fmt::compact(r)]),
                None => fill("setup.closed_loop", &[&st.concurrency_count]),
            },
        ))
        .child(st.open_loop.as_ref().map(|o| {
            prop(
                tr("setup.schedule"),
                fill(
                    "setup.schedule_of",
                    &[
                        &fmt::compact(o.target_per_s),
                        &fmt::compact(o.achieved_per_s),
                        &fmt::count(o.missed_count),
                        &o.lag_p99_ms.map(fmt::dur_ms).unwrap_or_else(|| "—".into()),
                        &fmt::dur_ms(o.max_lag_ms),
                    ],
                ),
            )
            .test_id("setup-schedule")
        }))
        .child(prop(
            tr("setup.duration"),
            fill(
                "setup.duration_of",
                &[&fmt::clock_s(st.duration_s), &fmt::clock_s(st.warmup_s)],
            ),
        ))
        .child((st.objects_count > 0).then(|| {
            prop(
                tr("setup.dataset"),
                format!(
                    "{} × {}",
                    fmt::count(st.objects_count),
                    fmt::bytes(st.object_size_bytes)
                ),
            )
        }))
        .child((!st.mix.is_empty()).then(|| {
            prop(
                tr("setup.mix"),
                st.mix
                    .iter()
                    .map(|(w, o)| format!("{w}× {o}"))
                    .collect::<Vec<_>>()
                    .join(" · "),
            )
        }))
        .child(
            m.write_path
                .as_ref()
                .filter(|w| w.shown())
                .map(|w| prop(tr("write.path"), write_line(w))),
        )
        .child(prop(tr("setup.seed"), st.seed.to_string()))
        .child(prop(tr("setup.started"), {
            // The viewer's time, as the sidebar writes it (11.1 N1: the stored UTC time).
            let locale = nsh_core::prelude::locale_settings();
            fmt::local_date_time(
                &st.started_at,
                locale.time_zone.as_str(),
                locale.short_date_pattern.as_str(),
                locale.hour_cycle.twelve_hour(),
            )
        }))
        .child(prop(
            tr("setup.client"),
            format!(
                "{} · {} · CPU {} · lag p99 {}",
                st.host,
                st.made_by,
                t.cpu_ratio.map(fmt::ratio).unwrap_or_else(|| "—".into()),
                t.sched_lag_p99_ms
                    .map(fmt::dur_ms)
                    .unwrap_or_else(|| "—".into())
            ),
        ))
        .child(prop(tr("setup.kept"), fmt::ratio(t.kept_ratio)))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .pt_1()
                .child(
                    kit::panel()
                        .px_2()
                        .py_1()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(mono(st.command.clone()).selectable(true)),
                )
                .child(btn(
                    tr("setup.copy"),
                    || Kind::Plain,
                    move || s.copy(cmd.clone()),
                )),
        )
}

/// One bar of every stage's share, then each stage with its share.
pub fn stage_bar(stages: &[crate::ui::data::StageBar]) -> View {
    let total: f64 = stages.iter().map(|s| s.ratio).sum::<f64>().max(1e-9);
    view()
        .flex_row()
        .test_id("stage-bar")
        .h(px(kit::bar_h(10.0)))
        .rounded(px(3.0))
        .overflow_hidden()
        .bg(move || theme().muted)
        .children(stages.iter().filter(|s| s.ratio > 0.0).map(|s| {
            view()
                .h_full()
                .w(relative((s.ratio / total) as f32))
                .bg(token(stage_token(&s.key)))
        }))
}

/// Each stage's share as a row: its swatch, name, a meter and the share.
fn stage_rows(stages: &[crate::ui::data::StageBar]) -> Vec<View> {
    let max = stages.iter().map(|s| s.ratio).fold(0.0, f64::max).max(1e-9);
    stages
        .iter()
        .filter(|s| s.ratio >= 0.001)
        .map(|st| {
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(swatch(stage_token(&st.key)))
                .child(
                    view()
                        .w(px(if kit::in_terminal() { 136.0 } else { 150.0 }))
                        .child(kit::term(
                            body(stage_name(&st.key)).number_of_lines(1),
                            &format!("stage.{}", st.key),
                        )),
                )
                .child(meter(st.ratio / max, stage_token(&st.key)))
                .child(small(fmt::ratio(st.ratio)).w(px(64.0)).tabular_nums())
        })
        .collect()
}

/// What more requests in flight and larger requests buy: behind a disclosure, and only of a
/// run whose rows say (the sizes of the selected range when there is one).
fn load(m: &Rc<ProfileModel>, cx: Ctx, open: Opened) -> Option<View> {
    let i = m.insight.as_ref()?;
    if i.inflight.is_none() && i.sizes.is_empty() {
        return None;
    }
    let m = m.clone();
    Some(kit::disclosure(
        tr("insight.load"),
        "load",
        open.load,
        move || {
            let m = m.clone();
            view().child(dynamic(move || {
                let r = cx.range.get();
                let m = m.clone();
                untracked(move || {
                    let whole = m.insight.as_ref();
                    let of = match &r {
                        Some(r) => r.insight.as_ref(),
                        None => whole,
                    };
                    view()
                        .gap_3()
                        .child(
                            whole
                                .and_then(|i| i.inflight.as_ref())
                                .and_then(insight::inflight),
                        )
                        .child(of.and_then(|i| insight::sizes(&i.sizes)))
                        .into_element()
                })
            }))
        },
    ))
}

/// Where the time went: every operation's stages, and the slowest 1 %'s real split as a
/// second bar, of the range when one is selected (9.9 O1: the tail stayed the whole run's).
fn time_went(m: &ProfileModel, cx: Ctx) -> View {
    let all = m.stages.clone();
    let tail = m.tail_stages.clone();
    let whole = m
        .insight
        .as_ref()
        .map(|i| (i.efficiency.clone(), i.headroom.clone()));
    view().test_id("time").child(dynamic(move || {
        let r = cx.range.get();
        let stages: Vec<crate::ui::data::StageBar> = match &r {
            Some(r) if !r.view.stages.is_empty() => r
                .view
                .stages
                .iter()
                .map(|s| crate::ui::data::StageBar {
                    key: s.key.clone(),
                    ratio: s.ratio,
                })
                .collect(),
            _ => all.clone(),
        };
        let tail: Vec<crate::ui::data::StageBar> = match &r {
            Some(r) => r
                .view
                .tail
                .iter()
                .map(|s| crate::ui::data::StageBar {
                    key: s.key.clone(),
                    ratio: s.ratio,
                })
                .collect(),
            None => tail.clone(),
        };
        let ins = match &r {
            Some(r) => r
                .insight
                .as_ref()
                .map(|i| (i.efficiency.clone(), i.headroom.clone())),
            None => whole.clone(),
        };
        untracked(move || {
            section(tr("profile.time"))
                .child(stage_bar(&stages))
                .children(stage_rows(&stages))
                .child((!tail.is_empty()).then(|| {
                    view()
                        .gap_1()
                        .pt_2()
                        .test_id("time-tail")
                        .child(caption(tr("profile.time_tail")))
                        .child(stage_bar(&tail))
                        .children(stage_rows(&tail))
                }))
                .child(ins.map(|(e, h)| insight::lines(&e, &h).pt_2()))
                .into_element()
        })
    }))
}

/// The units of the application's work, and the order of the operations in one of them.
fn units(m: &ProfileModel, cx: Ctx) -> Option<View> {
    let first = m.units.first()?;
    Some(
        section(tr("units.title"))
            .test_id("units")
            .child(whole_run(cx))
            .children(m.units.iter().map(insight::unit))
            .child(insight::unit_parts(&m.units.iter().collect::<Vec<_>>()))
            .child(
                (m.insight.as_ref())
                    .and_then(|i| insight::unit_pace(i.unit_pace.as_ref()?, m.window_s)),
            )
            .child(crate::report::units::UnitOrder::of(first).map(|o| insight::order(&o))),
    )
}

fn findings(s: Store, m: &Rc<ProfileModel>, cx: Ctx) -> View {
    // The findings are the whole run's, under a range too (9.11 B4).
    let sec = section(fill("profile.findings", &[&m.findings.len()])).child(whole_run(cx));
    if m.findings.is_empty() {
        return sec.child(small(tr("profile.no_findings")));
    }
    sec.children(m.findings.iter().map(|f| finding(s, m, f.clone())))
}

/// "Show all in a table": the rows a finding was made from, on demand.
fn finding_rows(m: &Rc<ProfileModel>, f: &FindingRow) -> Option<Closer> {
    let run = &m.rows.0;
    let q = m
        .has_rows()
        .then(|| Query::of_finding(run, &f.code, &f.op_ids))
        .flatten()?;
    let open = signal(false);
    let m = m.clone();
    let title = fill("evidence.of_finding", &[&finding_title(&f.code)]);
    Some((
        btn(
            move || {
                SharedString::from(if open.get() {
                    tr("evidence.hide")
                } else {
                    tr("evidence.show")
                })
            },
            || Kind::Ghost,
            move || open.update(|o| *o = !*o),
        )
        .test_id(&format!("rows-{}", f.code))
        .into_element(),
        dynamic(move || {
            let o = open.get();
            let (m, q, title) = (m.clone(), q.clone(), title.clone());
            untracked(move || {
                o.then(|| evidence::panel(&m, title, q, "finding-rows", move || open.set(false)))
            })
        })
        .into_element(),
    ))
}

/// Each verb: its numbers and its own stage split.
fn verbs(vs: &[VerbRow]) -> View {
    // On a terminal every part has its width, so a verb stays one row with its bar.
    let term = kit::in_terminal();
    section(tr("profile.verbs"))
        .test_id("verbs")
        .children(vs.iter().map(move |v| {
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_3()
                .py(px(if term { 0.0 } else { 4.0 }))
                .child(mono(v.verb.clone()).w(px(150.0)).number_of_lines(1))
                .child(
                    small(fill("verb.ops", &[&fmt::count(v.ops_count)]))
                        .w(px(72.0))
                        .tabular_nums(),
                )
                .child(
                    small(format!(
                        "p50 {} · p99 {}",
                        fmt::dur_ms(v.p50_ms),
                        fmt::dur_ms(v.p99_ms)
                    ))
                    .w(px(if crate::ui::kit::in_terminal() {
                        27.0 * 8.0
                    } else {
                        170.0
                    }))
                    .tabular_nums(),
                )
                // Its rates: operations and bytes per second, requests per operation.
                .child({
                    let rates = small(fill(
                        "verb.rates",
                        &[
                            &fmt::compact(v.ops_per_s),
                            &fmt::sig3(v.mib_per_s),
                            &fmt::sig3(v.requests_per_op),
                        ],
                    ))
                    .tabular_nums();
                    if term {
                        rates.w(px(44.0 * 8.0)).flex_shrink_0()
                    } else {
                        rates
                    }
                })
                .child(if term {
                    view().w(px(20.0 * 8.0)).child(stage_bar(&v.stages))
                } else {
                    view().flex_1().min_w(px(120.0)).child(stage_bar(&v.stages))
                })
                .child((v.throttled_ratio > 0.0).then(|| {
                    small(fill("verb.throttled", &[&fmt::ratio(v.throttled_ratio)]))
                        .text_color(move || Tone::Warn.color())
                }))
                .child((v.error_ratio > 0.0).then(|| {
                    small(format!(
                        "{} {}",
                        tr("metric.errors"),
                        fmt::ratio(v.error_ratio)
                    ))
                    .text_color(move || Tone::Crit.color())
                }))
        }))
}

/// The evidence chart of a finding (nothing when the run lacks its data).
fn evidence(m: &ProfileModel, f: &FindingRow) -> Option<View> {
    use crate::report::view::EvidenceChart;
    match f.chart? {
        EvidenceChart::HotKeys if !plots::hot_key_bars(m).1.is_empty() => {
            // Each hot key's share of all requests, and beside it of all throttling when any
            // was throttled (9.9 O4).
            let (throttle, bars) = plots::hot_key_bars(m);
            let label_w = if kit::in_terminal() { 168.0 } else { 190.0 };
            return Some(
                view()
                    .gap_1()
                    .pt_1()
                    .test_id(&format!("evidence-{}", f.code))
                    .child(caption(if throttle {
                        tr("plot.hot_keys_throttling")
                    } else {
                        tr("plot.hot_keys_requests")
                    }))
                    .children(
                        bars.into_iter()
                            .enumerate()
                            .map(move |(i, (key, share, thr))| {
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .test_id(&format!("hot-key-bar-{i}"))
                                    .child(mono(key).w(px(label_w)).number_of_lines(1))
                                    .child(meter(share, "series-a"))
                                    .child(small(fmt::ratio(share)).w(px(64.0)).tabular_nums())
                                    .child(thr.map(|t| {
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .gap_2()
                                            .child(meter(t, "warn"))
                                            .child(small(fmt::ratio(t)).w(px(64.0)).tabular_nums())
                                    }))
                            }),
                    ),
            );
        }
        EvidenceChart::StagesByApi if !m.api_stages.is_empty() => {
            // C3: each API's slowest 1 %, its stages stacked on one scale of time.
            let total = |a: &crate::report::charts::ApiStages| -> f64 {
                a.tail_ms.iter().map(|x| x.1).sum()
            };
            let max = m.api_stages.iter().map(total).fold(0.0, f64::max).max(1e-9);
            let label_w = if kit::in_terminal() { 168.0 } else { 190.0 };
            return Some(
                view()
                    .gap_1()
                    .pt_1()
                    .test_id(&format!("evidence-{}", f.code))
                    .role(AccessibilityRole::Image)
                    .label(plots::stages_by_api_summary(&m.api_stages))
                    .child(caption(tr("plot.stages_by_api")))
                    .children(m.api_stages.iter().map(|a| {
                        let t = total(a);
                        let stages: Vec<crate::ui::data::StageBar> = a
                            .tail_ms
                            .iter()
                            .map(|(k, v)| crate::ui::data::StageBar {
                                key: (*k).to_owned(),
                                ratio: v / t.max(1e-9),
                            })
                            .collect();
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(mono(a.api.clone()).w(px(label_w)).number_of_lines(1))
                            .child(
                                view().flex_1().min_w(px(0.0)).child(
                                    view()
                                        .w(relative((t / max).clamp(0.01, 1.0) as f32))
                                        .child(stage_bar(&stages)),
                                ),
                            )
                            .child(
                                small(fill(
                                    "plot.api_tail",
                                    &[&fmt::dur_ms(a.p99_ms), &fmt::dur_ms(t)],
                                ))
                                .w(px(170.0))
                                .tabular_nums(),
                            )
                    })),
            );
        }
        EvidenceChart::Amplification => {
            let b = &m.bytes;
            return Some(
                view()
                    .gap_1()
                    .pt_1()
                    .test_id(&format!("evidence-{}", f.code))
                    .child(caption(tr("details.bytes")))
                    .child(prop(
                        tr("bytes.read"),
                        format!(
                            "{} → {}",
                            fmt::bytes(b.logical_read_bytes),
                            fmt::bytes(b.backend_down_bytes)
                        ),
                    ))
                    .child(prop(
                        tr("bytes.amplification"),
                        fill(
                            "bytes.amplification_of",
                            &[
                                &fmt::sig3(b.read_amplification_ratio),
                                &fmt::sig3(b.overread_ratio),
                                &fmt::sig3(b.write_amplification_ratio),
                                &fmt::sig3(b.requests_per_op),
                            ],
                        ),
                    )),
            );
        }
        _ => {}
    }
    let (heading, plot) = plots::evidence(m, f.chart?)?;
    Some(
        view()
            .pt_1()
            .test_id(&format!("evidence-{}", f.code))
            .child(chart(heading, 96.0, move || Some(plot.clone()))),
    )
}

fn finding(s: Store, m: &Rc<ProfileModel>, f: FindingRow) -> View {
    let remedy = f.remedy.clone();
    let code = f.code.clone();
    let paths = remedy
        .iter()
        .map(|(p, v)| {
            if v.is_empty() {
                p.clone()
            } else {
                format!("{p} = {v}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let sev = f.severity;
    // Find brings the page here.
    let here = element_ref();
    let wanted = f.code.clone();
    effect(move || {
        if s.goto_finding.with(|c| c.as_deref() == Some(&*wanted)) {
            s.goto_finding.set(None);
            here.reveal(Default::default());
        }
    });
    view()
        .element_ref(&here)
        .gap_1()
        .py_2()
        .border_t_1()
        .border_color(move || theme().border)
        .test_id(&format!("finding-{}", f.code))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(badge(
                    tr_dyn(&format!("severity.{}", sev.label())).unwrap_or(sev.label()),
                    move || Tone::of_severity(sev),
                ))
                .child(view().flex_1().min_w(px(0.0)).child(kit::term(
                    strong(finding_title(&f.code)),
                    &format!("finding.{}", f.code),
                )))
                .child(mono(f.code.clone()).text_color(move || theme().muted_foreground)),
        )
        // In Chinese, what the finding means first: core's cause (with its numbers) is English.
        .child(
            (crate::ui::i18n::current() == crate::ui::i18n::Lang::Zh)
                .then(|| tr_dyn(&format!("meaning.{}", f.code)))
                .flatten()
                .map(|m| body(m).selectable(true)),
        )
        .child(
            f.card
                .cause
                .as_deref()
                .map(|c| body(crate::ui::i18n::core_text(c)).selectable(true)),
        )
        .child(f.card.evidence.clone().map(|e| small(e).selectable(true)))
        .children(
            f.items
                .iter()
                .map(|i| prop(evidence_label(i), evidence_value(i))),
        )
        .child(evidence(m, &f))
        .child(look_closer(m, &f))
        .child(if remedy.is_empty() {
            view()
                .flex_row()
                .gap_2()
                .child(caption(tr("profile.advice")))
                .child(
                    small(crate::ui::i18n::core_text(&f.advice))
                        .flex_1()
                        .selectable(true),
                )
        } else {
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(caption(tr("profile.remedy")))
                .child(mono(paths).flex_1().min_w(px(0.0)))
                .child(
                    btn(
                        tr("profile.try_remedy"),
                        || Kind::Primary,
                        move || s.prove_remedy(&code),
                    )
                    .accessibility_label(fill("profile.try_remedy_of", &[&f.code])),
                )
        })
        // What the remedy costs: `prove` measures it.
        .child(f.trade_off.and_then(|k| {
            tr_dyn(&format!("tradeoff.{k}")).map(|t| {
                view()
                    .flex_row()
                    .gap_2()
                    .child(caption(tr("profile.trade_off")))
                    .child(small(t).flex_1().selectable(true))
            })
        }))
}

/// An evidence value's label in the app's language (core's label when the catalog has none).
pub fn evidence_label(i: &crate::report::view::EvidenceItem) -> String {
    tr_dyn(&format!("ev.{}", i.key))
        .map(str::to_owned)
        .unwrap_or_else(|| i.label.clone())
}

/// An evidence value in the tiles' format (`9.67 ms`, `2.60 %`, `3.20×`).
pub fn evidence_value(i: &crate::report::view::EvidenceItem) -> String {
    use crate::report::view::EvidenceUnit as U;
    let a = i.amount;
    match i.unit {
        U::Ms => fmt::dur_ms(a),
        U::Seconds => fmt::dur_ms(a * 1000.0),
        U::Share => fmt::ratio(a),
        U::Times => format!("{}×", fmt::sig3(a)),
        U::Bytes => fmt::bytes(a.max(0.0) as u64),
        U::BytesPerS => format!("{}/s", fmt::bytes(a.max(0.0) as u64)),
        U::MibPerS => format!("{} MiB/s", fmt::sig3(a)),
        U::RequestsPerS | U::OpsPerS => format!("{}/s", fmt::compact(a)),
        U::Count if a.fract() == 0.0 && a >= 0.0 => fmt::count(a as u64),
        U::Count | U::Number => fmt::sig3(a),
    }
}

/// A button that shows the rows behind a finding, and what it shows.
type Closer = (AnyElement, AnyElement);

/// The ways to look behind a finding, their buttons on one line: its examples' waterfalls, its
/// rows.
fn look_closer(m: &Rc<ProfileModel>, f: &FindingRow) -> Option<View> {
    let (buttons, shown): (Vec<_>, Vec<_>) = [examples(m, f), finding_rows(m, f)]
        .into_iter()
        .flatten()
        .unzip();
    (!buttons.is_empty()).then(|| {
        view()
            .gap_1()
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    // Their words line up with the finding's: the buttons have no edge.
                    .ml(px(if kit::in_terminal() { -8.0 } else { -12.0 }))
                    .children(buttons),
            )
            .children(shown)
    })
}

/// "Show N examples": the waterfalls of the operations behind a finding, on demand.
fn examples(m: &ProfileModel, f: &FindingRow) -> Option<Closer> {
    if f.op_ids.is_empty() || !m.has_rows() {
        return None;
    }
    let ws = Rc::new(m.examples(&f.op_ids, 5));
    if ws.is_empty() {
        return None;
    }
    let open = signal(false);
    let n = ws.len();
    let code = f.code.clone();
    let id = format!("examples-{code}");
    Some((
        btn(
            move || -> SharedString {
                if open.get() {
                    tr("profile.hide_examples").into()
                } else {
                    fill("profile.examples", &[&n]).into()
                }
            },
            || Kind::Ghost,
            move || open.update(|o| *o = !*o),
        )
        .test_id(&id)
        .into_element(),
        dynamic(move || {
            let o = open.get();
            let ws = ws.clone();
            untracked(move || o.then(|| waterfalls(&ws, "examples")))
        })
        .into_element(),
    ))
}

/// Each verb: its numbers and its own stage split (of the range when one is selected).
fn verbs_section(m: &ProfileModel, cx: Ctx) -> Option<View> {
    if m.verbs.len() < 2 {
        return None;
    }
    let all = m.verbs.clone();
    Some(view().child(dynamic(move || {
        let r = cx.range.get();
        let vs = r.map(|r| r.verbs.clone()).unwrap_or_else(|| all.clone());
        untracked(|| verbs(&vs).into_element())
    })))
}

/// The slowest operations, request by request (of the range when one is selected).
fn slowest_section(m: &ProfileModel, cx: Ctx) -> View {
    let all = m.slowest.clone();
    view().child(dynamic(move || {
        let r = cx.range.get();
        let ws = r.map(|r| r.slowest.clone()).unwrap_or_else(|| all.clone());
        untracked(|| {
            section(tr("profile.slowest"))
                .child(waterfalls(&ws, "slowest"))
                .into_element()
        })
    }))
}

/// Every operation and request kept, to sort and search (of the range when one is selected).
///
/// Behind a disclosure: the table alone is a quarter of what opening a run makes, and most
/// readers come to the rows from a finding, an API or a chart.
fn rows_section(m: &Rc<ProfileModel>, cx: Ctx, open: Signal<bool>) -> View {
    let title = format!(
        "{} · {}",
        tr("evidence.title"),
        fmt::count(m.rows.0.ops.len() as u64)
    );
    let m = m.clone();
    kit::disclosure(title, "evidence-open", open, move || {
        let range = move || cx.link.range.get();
        evidence::table(m.clone(), Query::default(), range, true, "evidence")
    })
}

/// The timeline: a verb filter, then goodput, latency, throughput, requests, the problems per
/// second (when any) and in-flight on one time axis, sharing the crosshair and the selected
/// range.
fn timeline(m: &Rc<ProfileModel>, cx: Ctx) -> View {
    if m.timeline.is_empty() {
        return view();
    }
    let verbs = m.timeline_verbs.clone();
    let m = m.clone();
    let filter = (verbs.len() > 1).then(|| {
        let mut opts: Vec<(usize, SharedString)> = vec![(0, tr("timeline.every_verb").into())];
        opts.extend(
            verbs
                .iter()
                .enumerate()
                .map(|(i, v)| (i + 1, SharedString::from(v.clone()))),
        );
        view()
            .flex_row()
            .test_id("verb-filter")
            .label(tr("timeline.verb_filter"))
            .child(kit::segmented(
                opts,
                move || cx.verb.get(),
                move |i| cx.verb.set(i),
            ))
    });
    section(tr("profile.timeline"))
        .test_id("timeline")
        .child(filter)
        .child(dynamic(move || {
            let i = cx.verb.get();
            let m = m.clone();
            untracked(move || timeline_charts(&m, i, cx).into_element())
        }))
}

fn timeline_charts(m: &ProfileModel, i: usize, cx: Ctx) -> View {
    let verb = i
        .checked_sub(1)
        .and_then(|i| m.timeline_verbs.get(i))
        .cloned();
    let t = m.timeline_for(verb.as_deref());
    let all = &m.timeline;
    // Series the timeline does not split by verb say so.
    let every = |key: &'static str| -> String {
        if verb.is_some() {
            fill("timeline.all_verbs", &[&tr(key)])
        } else {
            tr(key).to_owned()
        }
    };
    let goodput_heading = match &verb {
        Some(v) => format!("{} · {v}", tr("metric.goodput")),
        None => tr("metric.goodput").to_owned(),
    };
    let latency_heading = match &verb {
        Some(v) => format!("{} · {v}", tr("profile.latency")),
        None => tr("profile.latency").to_owned(),
    };
    let link = cx.link;
    let layout = m.layout;
    // Every operation moved the same bytes: throughput is goodput's right axis, not a chart
    // of the same shape. A verb's goodput is not every operation's: then it has its chart.
    let on_goodput = match layout.throughput {
        ThroughputChart::OnGoodput { mib_per_op } => Some(mib_per_op),
        _ => None,
    };
    let target = m.setup.open_loop.as_ref().map(|o| o.target_per_s);
    let goodput = plots::goodput(&t).map(|p| {
        let p = match on_goodput.filter(|_| verb.is_none()) {
            Some(k) => plots::with_throughput_axis(p, k),
            None => p,
        };
        match target.filter(|_| verb.is_none()) {
            Some(r) => plots::with_rule(p, r, "axis", fill("plot.target", &[&fmt::compact(r)])),
            None => p,
        }
    });
    let cap = m.capacity.clone();
    let rate_ceiling = cap.as_ref().and_then(|c| c.rate_ceiling_requests_per_s);
    let inflight_ceiling = cap.as_ref().and_then(|c| c.inflight_ceiling);
    // C5: a limit that moved during the run rules its change points on the requests and the
    // problems charts, and draws each segment's rate over the requests.
    let segments = m.segments.clone();
    let (seg_requests, seg_problems) = (segments.clone(), segments.clone());
    view()
        .gap_2()
        .child(goodput.map(|p| {
            linked_chart(
                goodput_heading,
                110.0,
                move || Some(p.clone()),
                link,
                "chart-goodput",
            )
        }))
        .child(plots::latency(&t, &m.merged_for(&t)).map(|p| {
            linked_chart(
                latency_heading,
                110.0,
                move || Some(p.clone()),
                link,
                "chart-latency",
            )
        }))
        .child(
            m.insight
                .as_ref()
                .and_then(|i| {
                    let p = plots::stage_timeline(&i.stage_timeline, m.window_s)?;
                    Some((p, i.sampled))
                })
                .map(|(p, sampled)| {
                    view()
                        .gap_1()
                        .child(linked_chart(
                            every("insight.stages"),
                            110.0,
                            move || Some(p.clone()),
                            link,
                            "chart-stages",
                        ))
                        .child(sampled.then(|| small(tr("insight.sampled"))))
                }),
        )
        .child(
            plots::throughput(all)
                .filter(|_| {
                    layout.throughput == ThroughputChart::Own
                        || (verb.is_some() && on_goodput.is_some())
                })
                .map(|p| {
                    linked_chart(
                        every("timeline.throughput"),
                        90.0,
                        move || Some(p.clone()),
                        link,
                        "chart-throughput",
                    )
                }),
        )
        .child(
            plots::requests(all)
                .filter(|_| layout.requests || rate_ceiling.is_some() || segments.is_some())
                .map(|p| {
                    let p = match &seg_requests {
                        Some(s) => plots::with_segments(p, s, true),
                        None => p,
                    };
                    let p = match rate_ceiling {
                        Some(r) => plots::with_rule(
                            p,
                            r,
                            "warn",
                            fill("plot.rate_ceiling", &[&fmt::compact(r)]),
                        ),
                        None => p,
                    };
                    linked_chart(
                        every("timeline.requests"),
                        90.0,
                        move || Some(p.clone()),
                        link,
                        "chart-requests",
                    )
                }),
        )
        .child(plots::problems(all).map(|p| {
            let p = match &seg_problems {
                Some(s) => plots::with_segments(p, s, false),
                None => p,
            };
            linked_chart(
                every("timeline.problems"),
                70.0,
                move || Some(p.clone()),
                link,
                "chart-problems",
            )
        }))
        .child(plots::inflight(all).map(|p| {
            let p = match inflight_ceiling {
                Some((e, _, _)) => {
                    plots::with_rule(p, e, "warn", fill("plot.limit", &[&e.round()]))
                }
                None => p,
            };
            linked_chart(
                every("plot.inflight"),
                90.0,
                move || Some(p.clone()),
                link,
                "chart-inflight",
            )
        }))
        .child(plots::cpu(all).filter(|_| layout.cpu).map(|p| {
            linked_chart(
                every("plot.cpu"),
                70.0,
                move || Some(p.clone()),
                link,
                "chart-cpu",
            )
        }))
}

/// The latency distribution with its median and tail marked: of the selected range, else of
/// the verb the timeline shows, else of every operation.
fn distribution(m: &Rc<ProfileModel>, cx: Ctx) -> View {
    let m = m.clone();
    view().child(dynamic(move || {
        let r = cx.range.get();
        let i = cx.verb.get();
        let m = m.clone();
        untracked(move || {
            let verb = i
                .checked_sub(1)
                .and_then(|i| m.timeline_verbs.get(i))
                .cloned();
            let ranged_verb = match (&r, &verb) {
                (Some(r), Some(v)) => m.range_cdf_for(r.view.since_s, r.view.until_s, v),
                _ => None,
            };
            // Whether the chart is the verb's (9.10 B2: the heading named the verb over the
            // range's all-verb fallback, and not over a sampled verb's own distribution).
            let of_verb = verb.is_some() && (r.is_none() || ranged_verb.is_some());
            let (cdf, marks) = match (&r, &verb) {
                (Some(_), Some(_)) if ranged_verb.is_some() => {
                    let c = ranged_verb.unwrap_or_default();
                    let marks = plots::Marks::of(&c);
                    (c, marks)
                }
                (Some(r), _) => (
                    r.view.cdf.clone(),
                    plots::Marks {
                        p50_ms: r.view.p50_ms,
                        p99_ms: r.view.p99_ms,
                        p999_ms: r.view.p999_ms,
                    },
                ),
                (None, Some(v)) => {
                    let c = m.cdf_for(Some(v));
                    let marks = plots::Marks::of(&c);
                    (c, marks)
                }
                (None, None) => (
                    m.cdf.clone(),
                    plots::Marks {
                        p50_ms: m.p50_ms,
                        p99_ms: m.p99_ms,
                        p999_ms: m.p999_ms,
                    },
                ),
            };
            // C7: of the whole run, every verb's tail beside every operation's, and the
            // arrivals that never started shaded where the tail is a lower bound.
            let whole = r.is_none() && verb.is_none();
            let by_verb = if whole {
                plots::verb_tails(&m)
            } else {
                Vec::new()
            };
            let mut series = vec![(tr("plot.ops").to_owned(), &cdf)];
            series.extend(by_verb.iter().map(|(v, c)| (v.clone(), c)));
            let Some(mut p) = plots::tail(&series, Some(marks)) else {
                return view().into_element();
            };
            if let Some(o) = m.setup.open_loop.as_ref().filter(|_| whole) {
                p = plots::with_never_started(p, o.missed_count, o.intended_count);
            }
            let mut heading = if cdf.exact {
                tr("plot.tail").to_owned()
            } else {
                tr("plot.tail_buckets").to_owned()
            };
            if let Some(v) = verb.as_ref().filter(|_| of_verb) {
                heading = format!("{heading} · {v}");
            }
            section(tr("profile.distribution"))
                .test_id("distribution")
                .child(chart(heading, 150.0, move || Some(p.clone())))
                // Every verb's operations: a verb's own bands are its waterfall's to show.
                .child(
                    match (&r, &verb) {
                        (_, Some(_)) => None,
                        (Some(r), None) => r.insight.as_ref(),
                        (None, None) => m.insight.as_ref(),
                    }
                    .and_then(|i| insight::anatomy(&i.bands)),
                )
                .into_element()
        })
    }))
}

/// The heatmap, linked to the timeline; a click on a cell lists its slowest operations.
fn heat_section(m: &Rc<ProfileModel>, cx: Ctx) -> Option<View> {
    let all = m.heat.clone()?;
    let m = m.clone();
    let mh = m.clone();
    let cell = signal(None::<Cell>);
    let on_cell: Option<Rc<dyn Fn(Cell)>> = m
        .has_rows()
        .then(|| Rc::new(move |c: Cell| cell.set(Some(c))) as Rc<dyn Fn(Cell)>);
    Some(
        section("")
            .child(dynamic(move || {
                // The verb the timeline is filtered to (the whole run's heatmap when the rows
                // are sampled: it says so).
                let i = cx.verb.get();
                let verb = i
                    .checked_sub(1)
                    .and_then(|i| mh.timeline_verbs.get(i))
                    .cloned();
                let (h, heading) = match verb
                    .as_deref()
                    .and_then(|v| mh.heat_for(Some(v)).map(|h| (h, v)))
                {
                    Some((h, v)) => (h, format!("{} · {v}", tr("profile.heatmap"))),
                    None if verb.is_some() => (
                        all.clone(),
                        fill("timeline.all_verbs", &[&tr("profile.heatmap")]),
                    ),
                    None => (all.clone(), tr("profile.heatmap").to_owned()),
                };
                let on_cell = on_cell.clone();
                untracked(move || heatmap(heading, 150.0, h, Some(cx.link), on_cell).into_element())
            }))
            .child(dynamic(move || {
                let c = cell.get();
                let i = cx.verb.get();
                let m = m.clone();
                untracked(move || {
                    let verb = i
                        .checked_sub(1)
                        .and_then(|i| m.timeline_verbs.get(i))
                        .cloned();
                    c.map(|c| {
                        let hi = if c.hi_ms.is_finite() {
                            fmt::dur_ms(c.hi_ms)
                        } else {
                            "∞".into()
                        };
                        let title = fill(
                            "drill.cell",
                            &[&fmt::clock_s(c.t0_s), &fmt::dur_ms(c.lo_ms), &hi],
                        );
                        let q = Query {
                            kind: verb,
                            range_s: Some((c.t0_s, c.t1_s)),
                            took_ms: Some((c.lo_ms, c.hi_ms)),
                            ..Query::default()
                        };
                        evidence::panel(&m, title, q, "cell-drill", move || cell.set(None))
                    })
                })
            })),
    )
}

/// Waterfalls on one time axis with a hover readout of each request: its stages, the wait
/// before it, and what the response and connection said.
pub(super) fn waterfalls(ws: &[Waterfall], id: &'static str) -> View {
    let hover = signal(None::<String>);
    let span = ws.iter().map(|w| w.latency_us).max().unwrap_or(1).max(1) as f64;
    view()
        .gap_1()
        .test_id(id)
        .child(
            small(move || {
                SharedString::from(
                    hover
                        .get()
                        .unwrap_or_else(|| tr("profile.hover").to_owned()),
                )
            })
            .tabular_nums()
            .number_of_lines(2),
        )
        .children(ws.iter().map(|w| waterfall(w, span, hover)))
        .child(time_axis(span))
        .child(
            view().flex_row().flex_wrap().gap_3().children(
                [
                    "queue", "connect", "send", "ttfb", "body", "stall", "client", "retry",
                ]
                .map(|k| {
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(swatch(stage_token(k)))
                        .child(small(tr_dyn(&format!("req.{k}")).unwrap_or(k)))
                }),
            ),
        )
}

/// The waterfalls' time axis (C3): from the operation's start to the slowest one's end, under
/// the bars.
fn time_axis(span_us: f64) -> View {
    let label_w = if kit::in_terminal() { 168.0 } else { 190.0 };
    view()
        .flex_row()
        .gap_2()
        .test_id("waterfall-axis")
        .child(view().w(px(label_w)).flex_shrink_0())
        .child(
            view()
                .flex_row()
                .flex_1()
                .min_w(px(0.0))
                .justify_between()
                .children([0.0, 0.5, 1.0].map(|k| {
                    small(fmt::dur_us(span_us * k))
                        .tabular_nums()
                        .text_color(move || theme().muted_foreground)
                })),
        )
        .child(view().w(px(64.0)).flex_shrink_0())
}

/// What the hover readout says of one request.
fn bar_readout(b: &crate::ui::data::Bar) -> String {
    let mut s = format!(
        "{}{} · {}",
        b.label,
        if b.backoff_us > 0 {
            format!(
                " · {} {}",
                tr("req.retry"),
                fmt::dur_us(b.backoff_us as f64)
            )
        } else {
            String::new()
        },
        b.segs
            .iter()
            .map(|s| match s.phase {
                Some(p) => format!(
                    "{} {}",
                    tr_dyn(&format!("dial.{p}")).unwrap_or(p),
                    fmt::dur_us(s.us as f64)
                ),
                None => format!(
                    "{} {}",
                    tr_dyn(&format!("req.{}", s.stage)).unwrap_or(s.stage),
                    fmt::dur_us(s.us as f64)
                ),
            })
            .collect::<Vec<_>>()
            .join(" · ")
    );
    for (k, v) in &b.signals {
        let shown_v = match (*k, v.as_str()) {
            ("tail_cut", "hedged") => tr("sig_val.hedged"),
            ("aborted", "incomplete") => tr("sig_val.incomplete"),
            _ => v.as_str(),
        };
        s += &format!(" · {} {shown_v}", tr_dyn(&format!("sig.{k}")).unwrap_or(k));
    }
    if let Some(err) = &b.error {
        s += &format!(" · {} {err}", tr("sig.error"));
    }
    if let Some(req_id) = &b.request_id {
        s += &format!(" · {} {req_id}", tr("sig.request_id"));
    }
    s
}

fn waterfall(w: &Waterfall, span: f64, hover: Signal<Option<String>>) -> View {
    let label_w = if crate::ui::kit::in_terminal() {
        168.0
    } else {
        190.0
    };
    view()
        .gap(px(2.0))
        .pt_1()
        .child(
            view()
                .flex_row()
                .gap_2()
                .child(
                    strong(format!("{} {}", w.verb, fmt::dur_us(w.latency_us as f64)))
                        .flex_shrink_0(),
                )
                .child(
                    small(w.key.clone())
                        .number_of_lines(1)
                        .flex_1()
                        .min_w(px(0.0)),
                ),
        )
        .children(w.bars.iter().map(|b| {
            let readout = bar_readout(b);
            let readout_focus = readout.clone();
            let readout_a11y = readout.clone();
            let total = b.total_us.max(1) as f64;
            let failed = b.failed;
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .min_w(px(0.0))
                .rounded(px(2.0))
                .focusable(true)
                .focus_visible(kit::ring)
                .role(AccessibilityRole::Button)
                .label(readout_a11y)
                .on_focus(move || hover.set(Some(readout_focus.clone())))
                .on_blur(move || hover.set(None))
                .on_mouse_enter(move |_: &MouseEvent| hover.set(Some(readout.clone())))
                .on_mouse_leave(move |_: &MouseEvent| hover.set(None))
                .child(
                    small(b.label.clone())
                        .w(px(label_w))
                        .flex_shrink_0()
                        .number_of_lines(1)
                        .text_color(move || {
                            if failed {
                                Tone::Crit.color()
                            } else {
                                theme().muted_foreground
                            }
                        }),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_1()
                        .h(px(kit::bar_h(10.0)))
                        .min_w(px(0.0))
                        // Before the request: the backoff it waited since the previous attempt,
                        // as a thin line in the retry colour.
                        .child(view().w(relative(
                            ((b.start_us.saturating_sub(b.backoff_us)) as f64 / span).min(1.0)
                                as f32,
                        )))
                        .child((b.backoff_us > 0).then(|| {
                            view()
                                .h(px(kit::bar_h(2.0)))
                                .w(relative((b.backoff_us as f64 / span).min(1.0) as f32))
                                .bg(token("stage-retry"))
                        }))
                        .child(
                            view()
                                .flex_row()
                                .h_full()
                                .w(relative((total / span).clamp(0.002, 1.0) as f32))
                                .rounded(px(2.0))
                                .overflow_hidden()
                                .children(b.segs.iter().enumerate().map(|(i, s)| {
                                    // A phase after the first of its stage is set apart by a
                                    // hairline of the background (C3: DNS, TCP, TLS).
                                    let apart = s.phase.is_some()
                                        && i > 0
                                        && b.segs[i - 1].phase.is_some()
                                        && !kit::in_terminal();
                                    view()
                                        .h_full()
                                        .w(relative((s.us as f64 / total) as f32))
                                        .bg(token(stage_token(s.stage)))
                                        .child(apart.then(|| {
                                            view()
                                                .w(px(1.0))
                                                .h_full()
                                                .bg(move || theme().background)
                                        }))
                                })),
                        )
                        // C3: the bar's moments, as ticks over the track: the upload
                        // acknowledged and the service's own time (Server-Timing) on the bar,
                        // the end of the wait the service asked for (Retry-After) after it.
                        .children(
                            (!kit::in_terminal())
                                .then(|| {
                                    b.marks
                                        .iter()
                                        .map(|(kind, at)| {
                                            let x =
                                                ((b.start_us + at) as f64 / span).min(1.0) as f32;
                                            let kind = *kind;
                                            view()
                                                .absolute()
                                                .top(px(0.0))
                                                .bottom(px(0.0))
                                                .left(relative(x))
                                                .w(px(2.0))
                                                .bg(move || match kind {
                                                    "retry-after" => token("stage-retry")(),
                                                    _ => theme().foreground,
                                                })
                                                .test_id(&format!("mark-{kind}"))
                                        })
                                        .collect::<Vec<_>>()
                                })
                                .into_iter()
                                .flatten(),
                        ),
                )
                .child(
                    small(fmt::dur_us(b.total_us as f64))
                        .w(px(64.0))
                        .tabular_nums(),
                )
        }))
        .child(w.await_tree.clone().map(await_tree))
}

/// The async call stack captured while a slow operation was in flight, under its waterfall;
/// closed until asked.
fn await_tree(tree: String) -> View {
    let open = signal(false);
    view()
        .gap_1()
        .test_id("await-tree")
        .child(
            button()
                .on_press(move || open.update(|o| *o = !*o))
                .accessibility_label(move || Some(SharedString::from(tr("profile.await_tree"))))
                .test_id("await-tree-toggle")
                .flex_row()
                .items_center()
                .gap_1()
                .self_start()
                .rounded(px(4.0))
                .child(small(move || {
                    SharedString::from(format!(
                        "{} {}",
                        if open.get() { "▾" } else { "▸" },
                        tr("profile.await_tree")
                    ))
                })),
        )
        .child(dynamic(move || {
            let o = open.get();
            let tree = tree.clone();
            untracked(move || {
                o.then(|| {
                    kit::panel()
                        .px_2()
                        .py_1()
                        .test_id("await-tree-body")
                        .child(mono(tree).selectable(true))
                })
            })
        }))
}

/// The connections (core's [`crate::report::view::ConnectionView`]): reuse, dials and their
/// phases (proxy CONNECT included), and whether the network or the server is the limit — the
/// kernel's round trip, retransmits and window limits, the TLS handshakes, the cold start.
/// A run with no finding and no failed dial: nothing in Connections explains anything.
fn quiet_conns(m: &ProfileModel) -> bool {
    m.findings.is_empty() && m.conns.dial_failures_count == 0
}

fn conns(m: &ProfileModel, cx: Ctx) -> View {
    let c = &m.conns;
    let p50_p99 = |a: f64, b: f64| format!("p50 {} · p99 {}", fmt::dur_ms(a), fmt::dur_ms(b));
    section(tr("profile.connections"))
        .test_id("connections")
        .child(whole_run(cx))
        .child(
            prop(
                tr("conn.dialed"),
                if !c.observed {
                    tr("conn.not_observed").to_owned()
                } else if c.warmup_dialed_count > 0 {
                    fill(
                        "conn.dialed_of",
                        &[
                            &fmt::count(c.warmup_dialed_count),
                            &fmt::count(c.dialed_count),
                        ],
                    )
                } else {
                    fill("conn.dialed_window", &[&fmt::count(c.dialed_count)])
                },
            )
            .test_id("conn-dialed"),
        )
        .child(
            (c.dial_failures_count > 0)
                .then(|| prop(tr("conn.dial_failures"), fmt::count(c.dial_failures_count))),
        )
        .child(prop(
            tr("conn.reuse"),
            if c.observed {
                fmt::ratio(c.reuse_ratio)
            } else {
                tr("conn.not_observed").to_owned()
            },
        ))
        .child(prop(
            tr("conn.protocols"),
            [
                ("HTTP/1.1", c.http1_requests_count),
                ("HTTP/2", c.http2_requests_count),
            ]
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(p, n)| format!("{p} {}", fmt::count(*n)))
            .collect::<Vec<_>>()
            .join(" · "),
        ))
        .child((!c.tls.is_empty()).then(|| prop("TLS", c.tls.clone())))
        .child(c.proxy.clone().map(|p| prop(tr("conn.proxy"), p)))
        .child(prop(tr("conn.peak"), c.peak_inflight_count.to_string()))
        .children(c.dial.iter().map(|d| {
            prop(
                if d.key == "proxy" {
                    tr("conn.proxy_connect").to_owned()
                } else {
                    d.key.to_uppercase()
                },
                p50_p99(d.p50_ms, d.p99_ms),
            )
        }))
        .child(c.tcp.as_ref().map(|t| {
            view()
                .gap_1()
                .test_id("conn-tcp")
                .child(t.min_rtt_p50_us.map(|us| {
                    prop(tr("conn.min_rtt"), fmt::dur_us(us as f64)).test_id("conn-min-rtt")
                }))
                .child(prop(
                    tr("conn.rtt"),
                    format!(
                        "p50 {} · p99 {}",
                        fmt::dur_us(t.rtt_p50_us as f64),
                        fmt::dur_us(t.rtt_p99_us as f64)
                    ),
                ))
                // The smoothed round trip of a fast network is mostly the server's delay and
                // delayed acknowledgements: say so rather than let it read as the network.
                .child(
                    t.min_rtt_p50_us
                        .filter(|m| t.rtt_p50_us > m.saturating_mul(4) && t.rtt_p50_us > 1000)
                        .map(|_| small(tr("conn.rtt_inflated")).test_id("conn-rtt-note")),
                )
                .child(prop(
                    tr("conn.retransmitting"),
                    fill(
                        "conn.retransmitting_of",
                        &[
                            &fmt::count(t.retransmitting_connections_count),
                            &fmt::count(t.connections_count),
                            &fmt::count(t.retransmits_count),
                        ],
                    ),
                ))
                .child(prop(
                    tr("conn.limited"),
                    fill(
                        "conn.limited_of",
                        &[
                            &fmt::ratio(t.rwnd_limited_ratio),
                            &fmt::ratio(t.sndbuf_limited_ratio),
                        ],
                    ),
                ))
                .child((t.delivery_rate_p50_bits_per_s > 0).then(|| {
                    prop(
                        tr("conn.delivery"),
                        crate::report::view::fmt_bits(t.delivery_rate_p50_bits_per_s),
                    )
                }))
        }))
        .child(c.tls_handshakes.as_ref().map(|t| {
            prop(
                tr("conn.tls_handshakes"),
                fill(
                    "conn.tls_handshakes_of",
                    &[
                        &fmt::count(t.handshakes_count),
                        &fmt::ratio(t.resumption_ratio),
                        &fmt::count(t.hrr_count),
                    ],
                ),
            )
        }))
        .child(c.cold_start.as_ref().map(|s| {
            prop(
                tr("conn.cold_start"),
                fill(
                    "conn.cold_start_of",
                    &[
                        &p50_p99(s.connect_p50_ms, s.connect_p99_ms),
                        &p50_p99(s.first_ops_p50_ms, s.first_ops_p99_ms),
                    ],
                ),
            )
        }))
        .child(
            m.insight
                .as_ref()
                .and_then(|i| i.connections.as_ref())
                .and_then(|c| Some((plots::conn_lanes(c, m.window_s)?, c)))
                .map(|(p, c)| {
                    let (shown, all) = (c.lanes.len(), c.connections_count);
                    // A lane is a few points high, and the whole at most a chart.
                    let h = (shown as f32 * 8.0 + 30.0).clamp(80.0, 260.0);
                    view()
                        .gap_1()
                        .test_id("conn-lanes")
                        .child(linked_chart(
                            tr("insight.lanes").to_owned(),
                            h,
                            move || Some(p.clone()),
                            cx.link,
                            "chart-lanes",
                        ))
                        .child(
                            (all > shown as u64)
                                .then(|| small(fill("insight.lanes_of", &[&shown, &all]))),
                        )
                }),
        )
}
