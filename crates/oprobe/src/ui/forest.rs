//! A prove as a forest plot (C1): one row per metric, the change with its 95 % interval on an
//! axis the relative changes share (the shares, in percentage points, on their own), no change
//! ruled and the noise floor shaded. Core decides what each row is
//! ([`crate::report::charts::Forest`]); this only draws it.

use nsh_base::theme;
use nsh_core::canvas::{CanvasTextAlign, CanvasTextBaseline};
use nsh_core::prelude::*;

use crate::report::charts::{Forest, ForestRow, Promise};
use crate::ui::fmt::{self, Scale};
use crate::ui::i18n::{tr, trf};
use crate::ui::kit::{self, caption, paint, small};

/// A row's change as text: `+18.0 %` or `−1.20 pp`.
fn value(r: &ForestRow, v: f64) -> String {
    if r.points {
        fmt::points(v)
    } else {
        fmt::delta(v)
    }
}

/// `+18.0 % [+12.0 %, +25.0 %]`.
fn numbers(r: &ForestRow) -> String {
    format!(
        "{} [{}, {}]",
        value(r, r.change.estimate),
        value(r, r.change.low),
        value(r, r.change.high)
    )
}

/// A metric's name in the app's language, the objective marked.
fn label(r: &ForestRow) -> String {
    let name = crate::ui::jobs::metric_label(&r.metric);
    if r.objective {
        trf("forest.objective", &[&name])
    } else {
        name
    }
}

/// What a screen reader says: every row's change and interval, and whether it excludes no
/// change.
pub fn summary(f: &Forest) -> String {
    let rows: Vec<String> = f
        .rows
        .iter()
        .map(|r| {
            let clear = r.change.low > 0.0 || r.change.high < 0.0;
            trf(
                if clear {
                    "forest.a11y_row_clear"
                } else {
                    "forest.a11y_row_open"
                },
                &[&label(r), &numbers(r)],
            )
        })
        .collect();
    trf("forest.a11y", &[&rows.join("; ")])
}

const FONT: &str = "11px system-ui";

/// The x scale of the rows of one kind (`points` or relative).
fn scale(f: &Forest, points: bool) -> Scale {
    let (lo, hi) = f.axis(points);
    Scale {
        min: lo,
        max: hi,
        log: false,
    }
}

/// One row's bar over a canvas `w` × `h`: the noise floor (relative rows), no change, the
/// interval with its ends and the estimate.
fn paint_row(f: &Forest, r: &ForestRow, w: f32, h: f32) -> Painter {
    let x = scale(f, r.points);
    let sx = |v: f64| 2.0 + (x.norm(v).clamp(0.0, 1.0) as f32) * (w - 4.0);
    let mid = (h / 2.0).round() + 0.5;
    let mut p = Painter::new();
    if !r.points {
        let (a, b) = (sx(f.noise_ratio.0), sx(f.noise_ratio.1));
        p = p
            .global_alpha(0.18)
            .fill_color(paint("inconclusive"))
            .fill_rect(a, 0.0, (b - a).max(1.0), h)
            .global_alpha(1.0);
    }
    let z = sx(0.0).round() + 0.5;
    p = p
        .stroke_color(paint("axis"))
        .line_width(1.0)
        .begin_path()
        .move_to(z, 0.0)
        .line_to(z, h)
        .stroke();
    let tok = if r.objective {
        "series-a"
    } else {
        "stage-client"
    };
    let (a, e, b) = (sx(r.change.low), sx(r.change.estimate), sx(r.change.high));
    let cap = if kit::in_terminal() { 0.0 } else { 4.0 };
    p.stroke_color(paint(tok))
        .fill_color(paint(tok))
        .line_width(1.5)
        .begin_path()
        .move_to(a, mid)
        .line_to(b, mid)
        .move_to(a, mid - cap)
        .line_to(a, mid + cap)
        .move_to(b, mid - cap)
        .line_to(b, mid + cap)
        .stroke()
        .begin_path()
        .arc(e, mid, 3.5, 0.0, std::f32::consts::TAU)
        .fill()
}

/// The tick labels of the rows of one kind, under them.
fn paint_ticks(f: &Forest, points: bool, w: f32) -> Painter {
    let x = scale(f, points);
    let sx = |v: f64| 2.0 + (x.norm(v).clamp(0.0, 1.0) as f32) * (w - 4.0);
    let cw = if kit::in_terminal() { 8.0 } else { 6.6 };
    let target = ((w / (9.0 * cw)).floor() as usize).clamp(2, 5);
    let mut p = Painter::new()
        .font(FONT)
        .fill_color(paint("axis"))
        .text_align(CanvasTextAlign::Center)
        .text_baseline(CanvasTextBaseline::Top);
    let mut last = f32::NEG_INFINITY;
    for t in x.ticks(target) {
        let s = if points {
            fmt::points(t)
        } else {
            fmt::delta(t)
        };
        let px_ = sx(t);
        let half = s.chars().count() as f32 * cw / 2.0;
        if px_ - half < last + cw || px_ - half < 0.0 || px_ + half > w {
            continue;
        }
        last = px_ + half;
        p = p.fill_text(&s, px_, 1.0);
    }
    p
}

/// What a screen reader says of a promise (C6): what prove expected, and what each run
/// observed, inside the interval or not.
pub fn promise_summary(p: &Promise) -> String {
    let e = &p.expected;
    let marks: Vec<String> = p
        .observed
        .iter()
        .map(|m| {
            trf(
                if m.within {
                    "promise.a11y_within"
                } else {
                    "promise.a11y_outside"
                },
                &[&tr_by(m.by), &fmt::delta(m.observed_ratio)],
            )
        })
        .collect();
    trf(
        "promise.a11y",
        &[
            &p.objective.label(),
            &fmt::delta(e.estimate),
            &fmt::delta(e.low),
            &fmt::delta(e.high),
            &marks.join("; "),
        ],
    )
}

/// Who observed: the verifying run or production.
fn tr_by(by: &str) -> String {
    tr(if by == "production" {
        "promise.production"
    } else {
        "promise.verified"
    })
    .to_owned()
}

/// The promise's row: the expected interval, no change ruled, each observation a diamond (ok
/// inside the interval, warn outside).
fn paint_promise(p: &Promise, w: f32, h: f32) -> Painter {
    let (lo, hi) = p.axis();
    let x = Scale {
        min: lo,
        max: hi,
        log: false,
    };
    let sx = |v: f64| 2.0 + (x.norm(v).clamp(0.0, 1.0) as f32) * (w - 4.0);
    let mid = (h / 2.0).round() + 0.5;
    let z = sx(0.0).round() + 0.5;
    let (a, e, b) = (
        sx(p.expected.low),
        sx(p.expected.estimate),
        sx(p.expected.high),
    );
    let cap = if kit::in_terminal() { 0.0 } else { 4.0 };
    let mut pt = Painter::new()
        .stroke_color(paint("axis"))
        .line_width(1.0)
        .begin_path()
        .move_to(z, 0.0)
        .line_to(z, h)
        .stroke()
        .stroke_color(paint("series-a"))
        .fill_color(paint("series-a"))
        .line_width(1.5)
        .begin_path()
        .move_to(a, mid)
        .line_to(b, mid)
        .move_to(a, mid - cap)
        .line_to(a, mid + cap)
        .move_to(b, mid - cap)
        .line_to(b, mid + cap)
        .stroke()
        .begin_path()
        .arc(e, mid, 3.0, 0.0, std::f32::consts::TAU)
        .fill();
    for m in &p.observed {
        let c = sx(m.observed_ratio);
        let r = 4.5;
        pt = pt
            .fill_color(paint(if m.within { "ok" } else { "warn" }))
            .begin_path()
            .move_to(c, mid - r)
            .line_to(c + r, mid)
            .line_to(c, mid + r)
            .line_to(c - r, mid)
            .close_path()
            .fill();
    }
    pt
}

/// The prove's expected interval against what was observed after (C6): did it get what prove
/// promised?
pub fn promise(p: Promise) -> View {
    let summary = promise_summary(&p);
    let e = p.expected;
    let legend: Vec<String> = p
        .observed
        .iter()
        .map(|m| format!("◆ {} {}", tr_by(m.by), fmt::delta(m.observed_ratio)))
        .collect();
    let p = std::rc::Rc::new(p);
    view()
        .gap_1()
        .min_w(px(0.0))
        .test_id("case-promise")
        .role(AccessibilityRole::Image)
        .label(summary)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .min_w(px(0.0))
                .child(
                    small(trf(
                        "promise.expected",
                        &[
                            &fmt::delta(e.estimate),
                            &fmt::delta(e.low),
                            &fmt::delta(e.high),
                        ],
                    ))
                    .tabular_nums()
                    .number_of_lines(1),
                )
                .child(sized(move |w, h| paint_promise(&p, w, h), 18.0)),
        )
        .child(caption(legend.join("   ")))
}

/// A canvas that fills its box and repaints with its size.
fn sized(paint_at: impl Fn(f32, f32) -> Painter + 'static, h: f32) -> View {
    let size = signal((0.0_f32, 0.0_f32));
    view().h(px(h)).flex_1().min_w(px(0.0)).child(
        canvas(move || {
            let (w, h) = size.get();
            let _ = theme();
            if w > 0.0 {
                paint_at(w, h)
            } else {
                Painter::new()
            }
        })
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .on_layout(move |b: &Bounds<Points>| size.set((b.size.width.0, b.size.height.0))),
    )
}

/// The forest plot of a prove.
pub fn forest(f: Forest) -> View {
    let term = kit::in_terminal();
    let row_h = if term { 16.0 } else { 18.0 };
    let (label_w, num_w) = if term { (160.0, 232.0) } else { (150.0, 200.0) };
    let f = std::rc::Rc::new(f);
    let mut v = view()
        .gap_1()
        .min_w(px(0.0))
        .test_id("prove-forest")
        .role(AccessibilityRole::Image)
        .label(summary(&f))
        .child(caption(tr("forest.heading")));
    for points in [false, true] {
        let rows: Vec<ForestRow> = f
            .rows
            .iter()
            .filter(|r| r.points == points)
            .cloned()
            .collect();
        if rows.is_empty() {
            continue;
        }
        for r in rows {
            let (fr, rr) = (f.clone(), r.clone());
            v = v.child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .min_w(px(0.0))
                    .child(small(label(&r)).w(px(label_w)).number_of_lines(1))
                    .child(
                        small(numbers(&r))
                            .w(px(num_w))
                            .tabular_nums()
                            .number_of_lines(1),
                    )
                    .child(sized(move |w, h| paint_row(&fr, &rr, w, h), row_h)),
            );
        }
        let ft = f.clone();
        v = v.child(
            view()
                .flex_row()
                .gap_2()
                .min_w(px(0.0))
                .child(view().w(px(label_w + num_w + 8.0)))
                .child(sized(move |w, _| paint_ticks(&ft, points, w), 16.0)),
        );
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::charts::Interval;

    fn row(metric: &str, objective: bool, estimate: f64, low: f64, high: f64) -> ForestRow {
        ForestRow {
            metric: metric.into(),
            objective,
            points: metric.ends_with("_ratio"),
            change: Interval {
                estimate,
                low,
                high,
            },
        }
    }

    #[test]
    fn the_summary_states_each_interval_and_whether_it_excludes_no_change() {
        let f = Forest {
            rows: vec![
                row("goodput_ops_per_s", true, 0.18, 0.12, 0.25),
                row("p99_ms", false, -0.03, -0.08, 0.02),
                row("throttled_request_ratio", false, -0.012, -0.015, -0.009),
            ],
            noise_ratio: (-0.02, 0.02),
        };
        let s = summary(&f);
        let goodput = trf(
            "forest.objective",
            &[&crate::ui::jobs::metric_label("goodput_ops_per_s")],
        );
        assert!(
            s.contains(&trf(
                "forest.a11y_row_clear",
                &[&goodput, &"+18.0 % [+12.0 %, +25.0 %]"]
            )),
            "{s}"
        );
        let p99 = crate::ui::jobs::metric_label("p99_ms");
        assert!(
            s.contains(&trf("forest.a11y_row_open", &[&p99, &numbers(&f.rows[1])])),
            "{s}"
        );
        assert!(
            numbers(&f.rows[2]).contains("pp"),
            "{}",
            numbers(&f.rows[2])
        );
    }

    #[test]
    fn a_promise_says_what_prove_expected_and_what_each_run_observed() {
        use crate::report::charts::PromiseMark;
        let p = Promise {
            objective: crate::app::ProveObjective::Goodput,
            expected: Interval {
                estimate: 0.18,
                low: 0.12,
                high: 0.25,
            },
            observed: vec![
                PromiseMark {
                    by: "verified",
                    observed_ratio: 0.15,
                    within: true,
                },
                PromiseMark {
                    by: "production",
                    observed_ratio: 0.04,
                    within: false,
                },
            ],
        };
        let s = promise_summary(&p);
        assert!(s.contains("+18.0 %"), "{s}");
        assert!(
            s.contains(&trf(
                "promise.a11y_within",
                &[&tr("promise.verified"), &"+15.0 %"]
            )),
            "{s}"
        );
        assert!(
            s.contains(&trf(
                "promise.a11y_outside",
                &[&tr("promise.production"), &"+4.00 %"]
            )),
            "{s}"
        );
    }
}
