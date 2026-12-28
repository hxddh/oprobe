//! What a run says beyond its totals, as the app shows it (14.0; core's
//! [`crate::report::insight::Insight`]): the stages of each latency band, what more requests in
//! flight and larger requests buy, the connections as lanes, the waste and the headroom, and
//! what each layer did (on the Operator page, beside the layer).

use nsh_core::prelude::*;

use crate::report::insight::{
    Efficiency, FEW_ROWS, Headroom, InflightCurve, LatencyBand, LayerEffects, SizeBucket,
};
use crate::report::units::{StepLane, UnitOrder, UnitPace, UnitParts};
use crate::ui::chart::chart;
use crate::ui::i18n::{stage, tr, trf};
use crate::ui::kit::{self, caption, meter, small, stage_token, swatch, token};
use crate::ui::{fmt, plots};

/// Stages of one bar: `(key, value)`, of any unit.
type Parts<'a> = Vec<(&'a str, f64)>;

/// `parts` as one bar, as long as its share of `max`.
fn bar(parts: &Parts, max: f64) -> View {
    let total: f64 = parts.iter().map(|p| p.1).sum();
    view().flex_1().min_w(px(60.0)).child(
        view()
            .flex_row()
            .w(relative((total / max.max(1e-12)).clamp(0.01, 1.0) as f32))
            .h(px(kit::bar_h(10.0)))
            .rounded(px(3.0))
            .overflow_hidden()
            .children(parts.iter().filter(|p| p.1 > 0.0).map(|(k, v)| {
                view()
                    .h_full()
                    .w(relative((v / total.max(1e-12)) as f32))
                    .bg(token(stage_token(k)))
            })),
    )
}

/// The stages of `keys` as a legend.
fn legend<'a>(keys: impl Iterator<Item = &'a str>) -> View {
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_3()
        .children(keys.map(|k| {
            view()
                .flex_row()
                .items_center()
                .gap_1()
                .child(swatch(stage_token(k)))
                .child(small(stage(k)))
        }))
}

fn label_w() -> f32 {
    if kit::in_terminal() { 136.0 } else { 150.0 }
}

/// Where the operations of each latency band spent their time: every bar is the whole of its
/// band's mean operation, whose length is beside it.
pub fn anatomy(bands: &[LatencyBand]) -> Option<View> {
    if bands.len() < 2 {
        return None;
    }
    let parts = |b: &LatencyBand| -> Vec<(String, f64)> {
        b.stages
            .iter()
            .map(|s| (s.stage.clone(), s.mean_ms))
            .collect()
    };
    let used: Vec<String> = bands[0]
        .stages
        .iter()
        .map(|s| s.stage.clone())
        .filter(|k| {
            bands.iter().any(|b| {
                b.stages
                    .iter()
                    .any(|s| &s.stage == k && s.mean_ms > b.mean_ms * 0.005)
            })
        })
        .collect();
    let mut weak = false;
    let rows: Vec<View> = bands
        .iter()
        .map(|b| {
            weak |= b.weak();
            let p = parts(b);
            let p: Parts = p.iter().map(|(k, v)| (k.as_str(), *v)).collect();
            let top = b
                .top()
                .map(|(k, share)| trf("insight.mostly", &[&stage(k), &fmt::ratio(share)]));
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    small(format!("{}{}", b.label(), if b.weak() { " *" } else { "" }))
                        .w(px(96.0))
                        .tabular_nums(),
                )
                .child(bar(&p, b.mean_ms))
                .child(small(fmt::dur_ms(b.mean_ms)).w(px(64.0)).tabular_nums())
                .child(
                    small(top.unwrap_or_default())
                        .w(px(label_w() + 60.0))
                        .number_of_lines(1),
                )
        })
        .collect();
    Some(
        view()
            .gap_1()
            .test_id("latency-anatomy")
            .child(caption(tr("insight.anatomy")))
            .children(rows)
            .child(legend(used.iter().map(String::as_str)))
            .child(weak.then(|| small(trf("insight.few", &[&FEW_ROWS])))),
    )
}

/// Requests served and the time to first byte at each number of requests in flight.
pub fn inflight(c: &InflightCurve) -> Option<View> {
    let (served, ttfb) = plots::inflight_curve(c);
    let served = served?;
    Some(
        view()
            .gap_2()
            .test_id("inflight-curve")
            .child(small(match c.knee_count {
                Some(k) => trf("chart.fact_knee", &[&k]),
                None => tr("chart.fact_no_knee").to_owned(),
            }))
            .child(chart(tr("insight.served"), 120.0, move || {
                Some(served.clone())
            }))
            .child(ttfb.map(|p| chart(tr("insight.ttfb"), 100.0, move || Some(p.clone())))),
    )
}

/// The wait and the transfer of the requests of each size, on one scale of time.
pub fn sizes(v: &[SizeBucket]) -> Option<View> {
    if v.is_empty() {
        return None;
    }
    let max = v
        .iter()
        .map(|b| b.wait_p50_ms + b.transfer_p50_ms)
        .fold(0.0, f64::max);
    let weak = v.iter().any(|b| b.requests_count < FEW_ROWS);
    Some(
        view()
            .gap_1()
            .test_id("size-curve")
            .child(caption(tr("insight.sizes")))
            .children(v.iter().map(|b| {
                let write = b.direction == "write";
                let transfer = if write { "upload" } else { "download" };
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        small(format!(
                            "{} {}–{}{}",
                            tr(if write {
                                "insight.write"
                            } else {
                                "insight.read"
                            }),
                            fmt::bytes(b.from_bytes),
                            fmt::bytes(b.to_bytes),
                            if b.requests_count < FEW_ROWS {
                                " *"
                            } else {
                                ""
                            }
                        ))
                        .w(px(190.0))
                        .number_of_lines(1),
                    )
                    .child(bar(
                        &vec![("server", b.wait_p50_ms), (transfer, b.transfer_p50_ms)],
                        max,
                    ))
                    .child(
                        small(trf(
                            "insight.size_row",
                            &[
                                &fmt::count(b.requests_count),
                                &fmt::dur_ms(b.wait_p50_ms),
                                &fmt::dur_ms(b.transfer_p50_ms),
                                &b.stream_mib_per_s.map_or_else(
                                    || "—".to_owned(),
                                    |x| format!("{} MiB/s", fmt::sig3(x)),
                                ),
                            ],
                        ))
                        .w(px(330.0))
                        .tabular_nums()
                        .number_of_lines(1),
                    )
            }))
            .child(weak.then(|| small(trf("insight.few", &[&FEW_ROWS])))),
    )
}

/// One label's units: how long they take, and what they wait for.
pub fn unit(u: &crate::trace::UnitStats) -> View {
    let n = |v: f64| format!("{v:.1}");
    view()
        .gap_1()
        .child(kit::prop(
            u.label.clone(),
            format!(
                "{} · p50 {} · p99 {}",
                trf("units.count", &[&fmt::count(u.units_count)]),
                fmt::dur_ms(u.p50_ms),
                fmt::dur_ms(u.p99_ms)
            ),
        ))
        .child(small(trf(
            "units.each",
            &[
                &n(u.ops_per_unit),
                &n(u.requests_per_unit),
                &n(u.round_trips_per_unit),
                &n(u.waiting_reads_per_unit),
                &fmt::ratio(u.storage_ratio),
            ],
        )))
        .child((u.held_up_ratio >= 0.05).then(|| {
            small(trf(
                "units.held_up",
                &[
                    &fmt::ratio(u.held_up_ratio),
                    &u.held_up_by.as_deref().unwrap_or("—"),
                    &fmt::dur_ms(u.held_up_ms_mean),
                    &fmt::dur_ms(u.mean_ms),
                    &fmt::dur_ms(u.op_p50_ms),
                ],
            ))
        }))
}

/// What each label's mean unit is made of, on one scale of time: the storage, what one slow
/// operation added, and the application's own.
pub fn unit_parts(units: &[&crate::trace::UnitStats]) -> Option<View> {
    let max = units.iter().map(|u| u.mean_ms).fold(0.0, f64::max);
    if max <= 0.0 {
        return None;
    }
    let row = |u: &&crate::trace::UnitStats| {
        let p = UnitParts::of(u);
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(small(u.label.clone()).w(px(130.0)).number_of_lines(1))
            .child(bar(
                &vec![
                    ("server", p.storage_ms),
                    (SLOW_STAGE, p.held_up_ms),
                    ("client", p.own_ms),
                ],
                max,
            ))
            .child(small(fmt::dur_ms(u.mean_ms)).w(px(64.0)).tabular_nums())
    };
    Some(
        view()
            .gap_1()
            .pt_2()
            .test_id("unit-parts")
            .child(caption(tr("units.parts")))
            .children(units.iter().map(row))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_3()
                    .child(key(SENT, "units.storage"))
                    .child(key(SLOW, "units.slow"))
                    .child(key("stage-client", "units.own")),
            ),
    )
}

/// How many units run at once, what they wait for, and whether one starts when another ends.
pub fn unit_pace(p: &UnitPace, window_s: f64) -> Option<View> {
    let plot = plots::unit_pace(p, window_s)?;
    Some(
        view()
            .gap_1()
            .pt_2()
            .test_id("unit-pace")
            .child(chart(tr("units.pace"), 110.0, move || Some(plot.clone())))
            .child(
                p.follow
                    .map(|f| small(tr(if f { "units.follow" } else { "units.scheduled" }))),
            ),
    )
}

fn key(tok: &'static str, k: &'static str) -> View {
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .child(swatch(tok))
        .child(small(tr(k)))
}

/// The most operations the order chart shows.
const ORDER_ROWS: usize = 24;

/// The operations of one unit on its own time, in the order they started. Reads sent only
/// after another ended stand out: they may be able to run at once, or not.
pub fn order(o: &UnitOrder) -> View {
    let of = o.duration_ms.max(1e-9);
    let shown = o.lanes.len().min(ORDER_ROWS);
    let more = o.left_out_count + (o.lanes.len() - shown) as u64;
    let waited = o.lanes.iter().any(|l| l.waited);
    let slow = o.lanes.iter().any(|l| l.slow);
    let lane = |l: &StepLane| {
        let from = (l.start_ms / of).clamp(0.0, 0.99);
        let len = (l.duration_ms / of).clamp(0.01, 1.0 - from);
        let tok = if l.slow {
            SLOW
        } else if l.waited {
            WAITED
        } else {
            SENT
        };
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                small(format!("{} #{}", l.verb, l.object))
                    .w(px(130.0))
                    .number_of_lines(1),
            )
            .child(
                view()
                    .flex_row()
                    .flex_1()
                    .min_w(px(60.0))
                    .child(view().w(relative(from as f32)))
                    .child(
                        view()
                            .w(relative(len as f32))
                            .h(px(kit::bar_h(8.0)))
                            .rounded(px(2.0))
                            .bg(token(tok)),
                    ),
            )
            .child(small(fmt::dur_ms(l.duration_ms)).w(px(64.0)).tabular_nums())
    };
    view()
        .gap_1()
        .pt_2()
        .test_id("unit-order")
        .child(caption(trf(
            "units.order",
            &[&o.label, &fmt::dur_ms(o.duration_ms)],
        )))
        .children(o.lanes[..shown].iter().map(lane))
        .child((more > 0).then(|| small(trf("units.more", &[&fmt::count(more)]))))
        .child((waited || slow).then(|| {
            view()
                .flex_row()
                .flex_wrap()
                .gap_3()
                .child(key(SENT, "units.sent"))
                .child(waited.then(|| key(WAITED, "units.waited")))
                .child(slow.then(|| key(SLOW, "units.slow")))
        }))
        .child(waited.then(|| small(tr("units.waited_note"))))
}

/// The colors of an operation sent when nothing kept it, and of a read that waited in line.
const SENT: &str = "stage-server";
const WAITED: &str = "stage-queue";
/// An operation that held its unit up, and the stage drawn in the same color.
const SLOW: &str = "stage-retry";
const SLOW_STAGE: &str = "retry";

/// The efficiency and the headroom, one line each.
pub fn lines(e: &Efficiency, h: &Headroom) -> View {
    let mut a = Vec::new();
    if let Some(f) = e.first_attempt_success_ratio {
        a.push(trf("insight.first_attempt", &[&fmt::ratio(f)]));
    }
    a.push(trf(
        "insight.wasted",
        &[
            &fmt::ratio(e.wasted_request_ratio),
            &fmt::ratio(e.wasted_bytes_ratio),
        ],
    ));
    if let Some(c) = e.cpu_s_per_gib {
        a.push(trf("insight.cpu", &[&fmt::sig3(c)]));
    }
    let mut b = vec![match h.ceiling_used_ratio {
        Some(u) => trf(
            "insight.inflight_of",
            &[&fmt::sig3(h.inflight_mean), &fmt::ratio(u)],
        ),
        None => trf("insight.inflight", &[&fmt::sig3(h.inflight_mean)]),
    }];
    b.push(trf("insight.slowest", &[&fmt::ratio(h.slowest_time_ratio)]));
    if let (Some(s), Some(x)) = (&h.p99_stage, h.p99_stage_ratio) {
        b.push(trf("insight.p99_stage", &[&stage(s), &fmt::ratio(x)]));
    }
    view()
        .gap_1()
        .test_id("insight-lines")
        .child(kit::prop(tr("insight.efficiency"), a.join(" · ")))
        .child(kit::prop(tr("insight.headroom"), b.join(" · ")))
}

/// What layer `name` did in the run (`None`: the operator does not have it, or the run does
/// not say).
pub fn layer_effect(e: &LayerEffects, name: &str) -> Option<String> {
    let cut = |c: &crate::report::insight::CutEffect| {
        if c.cut_requests_count == 0 {
            tr("effect.cut_none").to_owned()
        } else {
            trf(
                "effect.cut",
                &[
                    &fmt::count(c.cut_requests_count),
                    &fmt::count(c.rescued_ops_count),
                    &fmt::count(c.failed_ops_count),
                ],
            )
        }
    };
    let line = match name {
        "concurrent_limit" => e.concurrent_limit.as_ref().map(|c| {
            trf(
                "effect.limit",
                &[
                    &fmt::ratio(c.waited_request_ratio),
                    &fmt::dur_ms(c.wait_mean_ms),
                    &fmt::ratio(c.used_ratio),
                ],
            )
        }),
        "retry" => e.retry.as_ref().map(|r| {
            if r.retries_count == 0 {
                tr("effect.retry_none").to_owned()
            } else {
                trf(
                    "effect.retry",
                    &[
                        &fmt::count(r.retries_count),
                        &fmt::count(r.rescued_ops_count),
                        &fmt::count(r.gave_up_ops_count),
                        &fmt::dur_ms(r.wait_mean_ms),
                    ],
                )
            }
        }),
        "tail_cut" => e.tail_cut.as_ref().map(cut),
        "timeout" => e.timeout.as_ref().map(cut),
        "cache" => e.cache.as_ref().map(|c| {
            trf(
                "effect.cache",
                &[
                    &fmt::ratio(c.hit_ratio),
                    &fmt::count(c.requests_saved_count),
                    &fmt::bytes(c.saved_bytes),
                ],
            )
        }),
        _ => None,
    };
    line.or_else(|| {
        e.not_observed
            .iter()
            .any(|l| l == name)
            .then(|| tr("effect.not_observed").to_owned())
    })
}

/// The meter of a value beside its text, for the steps of a prove.
pub fn metered(ratio: f64, tok: &'static str, value: String) -> View {
    view()
        .flex_row()
        .flex_1()
        .items_center()
        .gap_2()
        .child(meter(ratio, tok))
        .child(small(value).w(px(84.0)).tabular_nums())
}
