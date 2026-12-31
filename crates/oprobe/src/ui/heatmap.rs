//! The request heatmap: operations started per time bucket (x) and latency row (y, log), the
//! count as the cell's shade (a lightness ramp from the background to the series colour, opaque,
//! so a terminal draws a light cell as a light block rather than a sparse wash of dots), with a
//! colour key from the fewest to the most operations in a cell. It shares the time cursor and the selected range with the timeline ([`TimeLink`]): a
//! drag across it selects a range, and a click on a cell lists the operations behind it.

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::TouchEvent;
use nsh_core::element::TouchClaim;
use nsh_core::prelude::*;

use crate::ui::chart::{
    Frame, Gesture, TimeLink, Unit, axes, frame_for, on_brush, paint_time_overlay,
};
use crate::ui::data::Heat;
use crate::ui::fmt::{self, Scale};
use crate::ui::i18n::trf;
use crate::ui::kit::{self, caption, paint, small};
use crate::ui::plots::heat_legend;

/// One cell of the heatmap: its time bucket and latency row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    pub t0_s: f64,
    pub t1_s: f64,
    pub lo_ms: f64,
    /// The row's upper bound (infinite for the open last row).
    pub hi_ms: f64,
    pub count: u64,
}

fn x_scale(h: &Heat) -> Scale {
    Scale {
        min: 0.0,
        max: h.span_s.max(h.bucket_s * h.counts.len().max(1) as f64),
        log: false,
    }
}

/// The latency rows that hold any operation (the axis covers those, not every row).
fn used(h: &Heat) -> (usize, usize) {
    let rows = h.bounds_ms.len();
    let any = |r: usize| h.counts.iter().any(|c| c.get(r).copied().unwrap_or(0) > 0);
    let first = (0..rows).find(|r| any(*r)).unwrap_or(0);
    let last = (0..rows)
        .rev()
        .find(|r| any(*r))
        .unwrap_or(rows.saturating_sub(1));
    (first, last)
}

fn y_scale(h: &Heat) -> Scale {
    let (first, last) = used(h);
    let lo = h.bounds_ms.get(first).copied().unwrap_or(0.1).max(0.05);
    let hi = h
        .bounds_ms
        .get(last + 1)
        .copied()
        .unwrap_or_else(|| h.bounds_ms.last().copied().unwrap_or(1000.0) * 2.0);
    Scale::log(lo, hi.max(lo * 10.0))
}

/// A cell's shade for `n` operations when the fullest cell holds `max`, from 0.3 (one
/// operation: still visible) to 1 (the fullest), on a log scale.
pub fn cell_alpha(n: u64, max: u64) -> f32 {
    let lmax = (max.max(1) as f32).ln_1p();
    0.3 + 0.7 * ((n as f32).ln_1p() / lmax).min(1.0)
}

/// The colour of a cell of shade `t` ([`cell_alpha`]): the series colour mixed toward the
/// background in Oklab, opaque. A lightness ramp, not transparency: a terminal draws a fill
/// under half opacity as a sparse wash of dots, which hid the straggler band (W13).
fn shade(base: Hsla, bg: Hsla, t: f32) -> Hsla {
    let mut c = base.mix_oklab(bg, t);
    c.a = 1.0;
    c
}

/// The least a cell covers on a terminal: half a Cell (8 × 8 points), which it draws as a
/// half block.
const TERM_UNIT: (f32, f32) = (8.0, 8.0);

/// The rectangles a heatmap fills over the plot area `(x0, x1, y0, y1)`: `[x, y, w, h,
/// shade]`. In a window, one per non-empty cell. On a terminal (`term`), cells are snapped to
/// a grid of half Cells, each covering at least one, and a half Cell takes the shade of the
/// busiest cell in it: a column narrower than a Cell, or a row thinner than half of one, still
/// shows (W13: the straggler band of `lab://demo` drew in the first column only).
fn heat_rects(h: &Heat, area: (f32, f32, f32, f32), term: bool) -> Vec<[f32; 5]> {
    let (x, y) = (x_scale(h), y_scale(h));
    let (x0, x1, y0, y1) = area;
    let cw = (x1 - x0) * (h.bucket_s / x.max) as f32;
    let mut out = Vec::new();
    for (c, col) in h.counts.iter().enumerate() {
        for (r, n) in col.iter().enumerate() {
            if *n == 0 {
                continue;
            }
            let lo = h.bounds_ms[r].max(y.min);
            let hi = h.bounds_ms.get(r + 1).copied().unwrap_or(y.max);
            let py_lo = y0 - (y.norm(lo) as f32) * (y0 - y1);
            let py_hi = y0 - (y.norm(hi) as f32) * (y0 - y1);
            out.push([
                x0 + c as f32 * cw,
                py_hi,
                cw.max(1.0),
                (py_lo - py_hi).max(1.0),
                cell_alpha(*n, h.max),
            ]);
        }
    }
    if !term {
        return out;
    }
    let (uw, uh) = TERM_UNIT;
    let mut grid: std::collections::BTreeMap<(i32, i32), f32> = Default::default();
    for [rx, ry, rw, rh, t] in out {
        let (ca, cb) = ((rx / uw).floor() as i32, ((rx + rw) / uw).ceil() as i32);
        let (ra, rb) = ((ry / uh).floor() as i32, ((ry + rh) / uh).ceil() as i32);
        for gx in ca..cb.max(ca + 1) {
            for gy in ra..rb.max(ra + 1) {
                let v = grid.entry((gx, gy)).or_insert(0.0);
                *v = v.max(t);
            }
        }
    }
    grid.into_iter()
        .map(|((gx, gy), t)| [gx as f32 * uw, gy as f32 * uh, uw, uh, t])
        .collect()
}

/// The frame, with the margins of the time charts it is linked with.
fn frame(h: &Heat, link: Option<TimeLink>, hh: f32) -> Frame {
    let f = frame_for(&y_scale(h), Unit::Ms.f(), hh);
    link.map_or(f, |l| l.shared(f))
}

fn area(h: &Heat, link: Option<TimeLink>, w: f32, hh: f32) -> (f32, f32, f32, f32) {
    let f = frame(h, link, hh);
    (f.left, f.x1(w), f.y0(hh), f.top)
}

fn paint_heat(h: &Heat, f: Frame, w: f32, hh: f32) -> Painter {
    let x = x_scale(h);
    let y = y_scale(h);
    let (x0, x1, y0, y1) = (f.left, f.x1(w), f.y0(hh), f.top);
    let (base, bg) = (paint("series-a"), paint("background"));
    let mut p = Painter::new()
        .save()
        .begin_path()
        .rect(bounds(
            point(px(x0), px(y1)),
            size(px(x1 - x0), px(y0 - y1)),
        ))
        .clip();
    for [rx, ry, rw, rh, t] in heat_rects(h, (x0, x1, y0, y1), kit::in_terminal()) {
        p = p.fill_color(shade(base, bg, t)).fill_rect(rx, ry, rw, rh);
    }
    axes(p.restore(), f, w, hh, &x, &y, Unit::Clock.f(), Unit::Ms.f())
}

/// The cell under canvas point `at`.
fn cell_at(h: &Heat, link: Option<TimeLink>, w: f32, hh: f32, at: (f32, f32)) -> Option<Cell> {
    cell_in(h, area(h, link, w, hh), at)
}

/// The cell under `at` of a heatmap drawn over the plot area `(x0, x1, y0, y1)`.
fn cell_in(h: &Heat, area: (f32, f32, f32, f32), at: (f32, f32)) -> Option<Cell> {
    let y = y_scale(h);
    let (x0, x1, y0, y1) = area;
    if at.0 < x0 || at.0 > x1 || at.1 < y1 || at.1 > y0 {
        return None;
    }
    let t = x_scale(h).value(((at.0 - x0) / (x1 - x0)) as f64);
    let c = ((t / h.bucket_s.max(1e-9)) as usize).min(h.counts.len().saturating_sub(1));
    let ms = y.value(((y0 - at.1) / (y0 - y1)) as f64);
    let r = h.bounds_ms.iter().rposition(|b| *b <= ms).unwrap_or(0);
    Some(Cell {
        t0_s: c as f64 * h.bucket_s,
        t1_s: (c + 1) as f64 * h.bucket_s,
        lo_ms: h.bounds_ms[r],
        hi_ms: h.bounds_ms.get(r + 1).copied().unwrap_or(f64::INFINITY),
        count: h.counts.get(c)?.get(r).copied().unwrap_or(0),
    })
}

/// The cell at column `c` (time bucket) and row `r` (latency band).
fn cell_at_index(h: &Heat, c: usize, r: usize) -> Option<Cell> {
    Some(Cell {
        t0_s: c as f64 * h.bucket_s,
        t1_s: (c + 1) as f64 * h.bucket_s,
        lo_ms: *h.bounds_ms.get(r)?,
        hi_ms: h.bounds_ms.get(r + 1).copied().unwrap_or(f64::INFINITY),
        count: h.counts.get(c)?.get(r).copied().unwrap_or(0),
    })
}

/// The keyboard's cell after a step of `(dc, dr)` from `at` (the busiest cell when none).
fn step_cell(h: &Heat, at: Option<(usize, usize)>, dc: i64, dr: i64) -> Option<(usize, usize)> {
    let cols = h.counts.len();
    let rows = h.bounds_ms.len();
    if cols == 0 || rows == 0 {
        return None;
    }
    let (c, r) = at.unwrap_or_else(|| {
        h.counts
            .iter()
            .enumerate()
            .flat_map(|(c, col)| col.iter().enumerate().map(move |(r, n)| (*n, c, r)))
            .max()
            .map(|(_, c, r)| (c, r))
            .unwrap_or((0, 0))
    });
    if at.is_none() {
        return Some((c, r));
    }
    let clamp = |v: i64, n: usize| v.clamp(0, n as i64 - 1) as usize;
    Some((clamp(c as i64 + dc, cols), clamp(r as i64 + dr, rows)))
}

fn describe(c: &Cell) -> String {
    let hi = if c.hi_ms.is_finite() {
        fmt::dur_ms(c.hi_ms)
    } else {
        "∞".into()
    };
    format!(
        "{} · {}–{} · {} ops",
        fmt::clock_s(c.t0_s),
        fmt::dur_ms(c.lo_ms),
        hi,
        c.count
    )
}

/// The colour key: the fewest operations in a cell, a ramp, the most.
fn legend(h: &Heat) -> View {
    let (lo, hi) = heat_legend(h);
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .flex_shrink_0()
        .test_id("heatmap-legend")
        .child(small(fmt::count(lo)).tabular_nums())
        .child(
            canvas(move || {
                let _ = theme();
                let (base, bg) = (paint("series-a"), paint("background"));
                let mut p = Painter::new();
                for i in 0..12 {
                    let n = (lo as f64
                        * ((hi.max(1) as f64 / lo.max(1) as f64).powf(i as f64 / 11.0)))
                    .round() as u64;
                    p = p.fill_color(shade(base, bg, cell_alpha(n, hi))).fill_rect(
                        i as f32 * 5.0,
                        1.0,
                        5.0,
                        8.0,
                    );
                }
                p
            })
            .w(px(60.0))
            .h(px(10.0)),
        )
        .child(small(trf("heat.ops_per_cell", &[&fmt::count(hi)])).tabular_nums())
}

/// The heatmap: `link` shares the time cursor and range with the timeline (a drag selects a
/// range), `on_cell` hears a click on a cell.
pub fn heatmap(
    heading: String,
    height: f32,
    data: Heat,
    link: Option<TimeLink>,
    on_cell: Option<Rc<dyn Fn(Cell)>>,
) -> View {
    let size = signal((0.0_f32, 0.0_f32));
    let hover = signal(None::<(f32, f32)>);
    // The keyboard's cell (column, row): arrows move it, Enter drills into it (10.0 P4).
    let kb = signal(None::<(usize, usize)>);
    let focused = signal(false);
    let h = Rc::new(data);
    let hk = h.clone();
    let on_cell_k = on_cell.clone();
    effect(move || {
        if !focused.get() {
            return;
        }
        let opts = KeyOptions {
            when: nsh_core::keymap::When::NotEditing,
            repeat: true,
            for_focus: true,
            ..Default::default()
        };
        for (key, dc, dr) in [
            ("left", -1, 0),
            ("right", 1, 0),
            ("up", 0, 1),
            ("down", 0, -1),
        ] {
            let hk = hk.clone();
            on_key_with(key, opts, move |_| {
                kb.set(step_cell(&hk, kb.get_untracked(), dc, dr));
            });
        }
        let hk = hk.clone();
        let on_cell_k = on_cell_k.clone();
        on_key_with("enter", opts, move |_| {
            if let (Some(f), Some((c, r))) = (&on_cell_k, kb.get_untracked())
                && let Some(cell) = cell_at_index(&hk, c, r)
            {
                f(cell);
            }
        });
    });
    let (h0, h1, h2, h3, h4, h5) = (
        h.clone(),
        h.clone(),
        h.clone(),
        h.clone(),
        h.clone(),
        h.clone(),
    );
    let cursor = link.map(|l| l.cursor);
    if let Some(l) = link {
        let h = h.clone();
        l.reserve("heatmap", move || {
            let (w, hh) = size.get();
            (w > 0.0).then(|| frame(&h, None, hh))
        });
    }
    let gesture = Gesture::new();
    let label = trf(
        "heat.a11y",
        &[&heading, &fmt::clock_s(x_scale(&h).max), &fmt::count(h.max)],
    );
    let overlay = canvas(move || {
        let (w, hh) = size.get();
        let c = cursor.and_then(|c| c.get());
        let band = link.and_then(|l| l.shaded());
        if w <= 0.0 {
            return Painter::new();
        }
        paint_time_overlay(
            Painter::new(),
            &x_scale(&h3),
            area(&h3, link, w, hh),
            c,
            band,
        )
    })
    .absolute()
    .top(px(0.0))
    .left(px(0.0))
    .right(px(0.0))
    .bottom(px(0.0))
    .test_id("heatmap")
    .role(AccessibilityRole::Image)
    .label(label)
    .on_mouse_move(move |e: &MouseEvent| {
        let at = (e.position.x.0, e.position.y.0);
        hover.set(Some(at));
        if let Some(c) = cursor {
            let (w, hh) = size.get_untracked();
            let (x0, x1, _, _) = area(&h4, link, w, hh);
            let t = (at.0 >= x0 && at.0 <= x1)
                .then(|| x_scale(&h4).value(((at.0 - x0) / (x1 - x0)) as f64));
            c.set(t);
        }
    })
    .on_mouse_leave(move |_: &MouseEvent| {
        hover.set(None);
        if let Some(c) = cursor {
            c.set(None);
        }
    })
    .focusable(true)
    .focus_visible(|s| if kit::in_terminal() { s } else { kit::ring(s) })
    .on_focus(move || {
        focused.set(true);
        if kb.get_untracked().is_none() {
            kb.set(step_cell(&h0, None, 0, 0));
        }
    })
    .on_blur(move || {
        focused.set(false);
        kb.set(None);
    });
    let overlay = match link {
        Some(link) => {
            overlay
                .claim_touches(TouchClaim::on_start())
                .on_touch(move |e: &TouchEvent| {
                    let (w, hh) = size.get_untracked();
                    let (x0, x1, _, _) = area(&h5, Some(link), w, hh);
                    let xs = x_scale(&h5);
                    let to_t = |hx: f32| {
                        (hx >= x0 - 1.0 && hx <= x1 + 1.0)
                            .then(|| xs.value(((hx - x0) / (x1 - x0)).clamp(0.0, 1.0) as f64))
                    };
                    let tap = |x: f32, y: f32| {
                        if let (Some(f), Some(c)) =
                            (&on_cell, cell_at(&h5, Some(link), w, hh, (x, y)))
                        {
                            f(c);
                        }
                    };
                    on_brush(e, link, gesture, &to_t, &tap);
                })
        }
        None => overlay,
    };
    view()
        .gap_1()
        .min_w(px(0.0))
        .child(
            view()
                .flex_row()
                .gap_3()
                .h(px(16.0))
                .items_center()
                .min_w(px(0.0))
                .child(caption(heading).flex_shrink_0())
                .child(legend(&h))
                .child(
                    small(move || {
                        let (w, hh) = size.get_untracked();
                        SharedString::from(
                            hover
                                .get()
                                .and_then(|at| cell_at(&h1, link, w, hh, at))
                                .or_else(|| kb.get().and_then(|(c, r)| cell_at_index(&h1, c, r)))
                                .map(|c| describe(&c))
                                .unwrap_or_default(),
                        )
                    })
                    .tabular_nums()
                    .number_of_lines(1)
                    .flex_1()
                    .min_w(px(0.0)),
                ),
        )
        .child(
            view()
                .h(px(height))
                .min_w(px(0.0))
                .child(
                    canvas(move || {
                        let (w, hh) = size.get();
                        let _ = theme();
                        if w > 0.0 {
                            paint_heat(&h2, frame(&h2, link, hh), w, hh)
                        } else {
                            Painter::new()
                        }
                    })
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .right(px(0.0))
                    .bottom(px(0.0))
                    .on_layout(move |frame: &Bounds<Points>| {
                        size.set((frame.size.width.0, frame.size.height.0))
                    }),
                )
                .child(overlay),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_reads_its_bucket_and_row() {
        let h = Heat {
            bucket_s: 1.0,
            bounds_ms: vec![0.0, 1.0, 10.0, 100.0],
            counts: vec![vec![0, 3, 0, 0], vec![0, 0, 5, 0]],
            max: 5,
            span_s: 2.0,
            fine: false,
        };
        assert!(cell_alpha(1, 5) < cell_alpha(5, 5));
        assert!((cell_alpha(5, 5) - 1.0).abs() < 1e-6);
        let area = (50.0, 390.0, 130.0, 6.0);
        let (x0, x1, y0, y1) = area;
        let y = y_scale(&h);
        let py = |ms: f64| y0 - (y.norm(ms) as f32) * (y0 - y1);
        let c = cell_in(&h, area, (x0 + (x1 - x0) * 0.75, py(30.0))).unwrap();
        assert_eq!(
            (c.t0_s, c.t1_s, c.lo_ms, c.hi_ms, c.count),
            (1.0, 2.0, 10.0, 100.0, 5)
        );
        assert!(cell_in(&h, area, (0.0, 0.0)).is_none());
        // The keyboard starts on the busiest cell and stays inside the grid.
        assert_eq!(step_cell(&h, None, 0, 0), Some((1, 2)));
        assert_eq!(step_cell(&h, Some((1, 2)), 1, 5), Some((1, 3)));
        assert_eq!(step_cell(&h, Some((1, 2)), -1, -1), Some((0, 1)));
        assert_eq!(cell_at_index(&h, 0, 1).unwrap().count, 3);
    }

    /// W13: 600 one-second columns across 340 points (half a point each), a busy band at
    /// 10–20 ms and one straggler a second at 200–500 ms.
    #[test]
    fn a_terminal_draws_every_straggler_column_as_at_least_a_half_cell() {
        let bounds_ms = vec![0.0, 1.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0];
        let counts: Vec<Vec<u64>> = (0..600)
            .map(|_| vec![0, 0, 900, 0, 0, 0, 1, 0, 0])
            .collect();
        let h = Heat {
            bucket_s: 1.0,
            bounds_ms,
            counts,
            max: 900,
            span_s: 600.0,
            fine: false,
        };
        let area = (56.0, 396.0, 144.0, 0.0);
        let y = y_scale(&h);
        let py = |ms: f64| area.2 - (y.norm(ms) as f32) * (area.2 - area.3);
        let (top, bottom) = (py(500.0), py(200.0));
        let rects = heat_rects(&h, area, true);
        assert!(
            rects.iter().all(|r| r[2] >= 8.0 && r[3] >= 8.0),
            "half cells"
        );
        let straggler: Vec<&[f32; 5]> = rects
            .iter()
            .filter(|r| r[1] < bottom && r[1] + r[3] > top)
            .collect();
        // The band runs the whole width, not one column.
        let from = straggler.iter().map(|r| r[0]).fold(f32::MAX, f32::min);
        let to = straggler.iter().map(|r| r[0] + r[2]).fold(0.0, f32::max);
        assert!(from <= area.0 + 8.0 && to >= area.1 - 8.0, "{from}..{to}");
        // Light, not missing: the fewest operations' shade.
        assert!(
            straggler
                .iter()
                .all(|r| (r[4] - cell_alpha(1, 900)).abs() < 1e-6)
        );
        // A window keeps one rectangle per cell.
        assert_eq!(heat_rects(&h, area, false).len(), 1200);
    }

    #[test]
    fn a_cell_shade_is_opaque_and_darker_with_more_operations() {
        let base = Hsla {
            h: 0.58,
            s: 0.9,
            l: 0.43,
            a: 1.0,
        };
        let bg = Hsla {
            h: 0.0,
            s: 0.0,
            l: 1.0,
            a: 1.0,
        };
        let (few, many) = (shade(base, bg, cell_alpha(1, 900)), shade(base, bg, 1.0));
        assert_eq!((few.a, many.a), (1.0, 1.0));
        assert!(few.l > many.l, "{few:?} {many:?}");
    }
}
