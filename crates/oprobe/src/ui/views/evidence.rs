//! The evidence table: the operations or requests behind a number (core's
//! [`crate::report::evidence`]), however many there are. It sorts by any column, narrows by kind,
//! outcome and key, and shows the requests of the row chosen as a waterfall under it. The
//! Profile opens one wherever a number has rows behind it: a finding, an API, a heatmap cell, and
//! as its own section for the window or the range selected.

use std::rc::Rc;

use nsh_base::{
    DataTableAlign, DataTableColumn, DataTableRange, DataTableRows, DataTableSelection,
    DataTableSort, DataTableSortDirection, SelectItem, data_table, select, theme,
};
use nsh_core::prelude::*;

use super::dialogs::{ITEM_CLASS, POPUP_CLASS, popup_face};
use super::profile::waterfalls;
use super::shell::fill;
use crate::report::evidence::{Found, Line, Of, Only, Query, Sort};
use crate::ui::data::ProfileModel;
use crate::ui::fmt;
use crate::ui::i18n::{tr, tr_dyn};
use crate::ui::kit::{self, field, segmented, small};

/// The rows made beyond those in view, so a scroll finds them there.
const AHEAD: u32 = 40;
/// The most rows shown at once; the others scroll.
const SHOWN: usize = 10;

/// A column: its key, its sort, its width and whether it is a number.
type Column = (&'static str, Sort, f32, bool);

fn columns(of: Of) -> &'static [Column] {
    match of {
        Of::Operations => &[
            ("at", Sort::Start, 92.0, true),
            ("verb", Sort::Kind, 116.0, false),
            ("key", Sort::Key, 200.0, false),
            ("latency", Sort::Time, 88.0, true),
            ("bytes", Sort::Bytes, 88.0, true),
            ("attempts", Sort::Attempts, 108.0, true),
            ("outcome", Sort::Status, 168.0, false),
        ],
        Of::Requests => &[
            ("at", Sort::Start, 92.0, true),
            ("api", Sort::Kind, 116.0, false),
            ("key", Sort::Key, 200.0, false),
            ("total", Sort::Time, 88.0, true),
            ("ttfb_only", Sort::Ttfb, 88.0, true),
            ("bytes", Sort::Bytes, 88.0, true),
            ("attempt", Sort::Attempts, 108.0, true),
            ("status", Sort::Status, 168.0, false),
        ],
    }
}

fn heading(key: &str) -> &'static str {
    match key {
        "bytes" => tr("evidence.bytes"),
        "attempt" => tr("evidence.attempt"),
        "outcome" => tr("evidence.outcome"),
        k => tr_dyn(&format!("col.{k}")).unwrap_or(""),
    }
}

fn cell(l: &Line, key: &str) -> String {
    match key {
        "at" => format!("{:.3} s", l.t_us as f64 / 1e6),
        "verb" | "api" => l.kind.clone(),
        // The run's own prefix is on every key it wrote: what differs is what follows.
        "key" => match l.key.split_once('/') {
            Some((p, rest)) if p.starts_with("oprobe-run-") => rest.to_owned(),
            _ => l.key.clone(),
        },
        "latency" | "total" => fmt::dur_us(l.took_us as f64),
        "ttfb_only" => l.ttfb_us.map(|t| fmt::dur_us(t as f64)).unwrap_or_default(),
        "bytes" => fmt::bytes(l.bytes),
        "attempts" | "attempt" => l.attempts.to_string(),
        "outcome" if l.ok => tr("evidence.ok").to_owned(),
        "outcome" => l
            .error
            .clone()
            .unwrap_or_else(|| tr("evidence.failed").to_owned()),
        _ => {
            let status = match l.status {
                Some(0) | None => tr("evidence.no_answer").to_owned(),
                Some(s) => s.to_string(),
            };
            match &l.error {
                Some(e) => format!("{status} {e}"),
                None => status,
            }
        }
    }
}

/// What a sort of the table reads as in a [`Query`]; the third press of a title (`None`) goes
/// back to what the table opened with.
fn sorted(of: Of, s: Option<&DataTableSort>, first: &Query) -> (Sort, bool) {
    s.and_then(|s| {
        let c = columns(of).iter().find(|c| c.0 == &*s.key)?;
        Some((c.1, s.direction == DataTableSortDirection::Descending))
    })
    .unwrap_or(if of == first.of {
        (first.sort, first.descending)
    } else {
        (Sort::Time, true)
    })
}

/// The rows of `first`, sortable, with the requests of the row chosen under them. `filters` adds
/// the choice of operations or requests, of a kind and an outcome, and the key's search. `id`
/// names its parts (`{id}-table`, `{id}-count`).
pub fn table(
    m: Rc<ProfileModel>,
    first: Query,
    range: impl Fn() -> Option<(f64, f64)> + 'static,
    filters: bool,
    id: &'static str,
) -> View {
    let query = signal(first.clone());
    let found = signal(None::<Rc<Found>>);
    let opened = signal(None::<u64>);
    let view_at = signal((0u32, AHEAD));
    let asked = computed(move || {
        let mut q = query.get();
        if let Some(r) = range() {
            q.range_s = Some(r);
        }
        q
    });
    // Every row of the run is looked at, off the UI thread; a query that is replaced while it
    // runs ends with this effect's run.
    let run = m.rows.0.clone();
    effect(move || {
        let q = asked.get();
        let run = run.clone();
        spawn(async move {
            if let Some(f) = crate::ui::jobs::off_thread(move || q.find(&run)).await {
                batch(|| {
                    opened.set(None);
                    view_at.set((0, AHEAD));
                    found.set(Some(Rc::new(f)));
                });
            }
        });
    });
    let (md, mo, mw) = (m.clone(), m.clone(), m.clone());
    // Apart, so that a sort or a letter of the key does not make the table again.
    let of = computed(move || query.with(|q| q.of));
    view()
        .gap_2()
        .min_w(px(0.0))
        .test_id(id)
        .child(filters.then(|| controls(&m, query)))
        .child(
            small(move || {
                SharedString::from(match found.get() {
                    None => tr("evidence.reading").to_owned(),
                    Some(f) if f.sampled => fill("evidence.count_kept", &[&exact(f.len())]),
                    Some(f) => fill("evidence.count", &[&exact(f.len())]),
                })
            })
            .tabular_nums()
            .test_id(&format!("{id}-count")),
        )
        .child(dynamic(move || {
            // Another table for the other kind of rows; the rows of one only change in place.
            let of = of.get();
            let (md, mo) = (md.clone(), mo.clone());
            let first = first.clone();
            untracked(move || {
                data_table()
                    .test_id(&format!("{id}-table"))
                    .accessibility_label(tr(match of {
                        Of::Operations => "evidence.operations",
                        Of::Requests => "evidence.requests",
                    }))
                    .h(move || {
                        let n = found.with(|f| f.as_ref().map_or(3, |f| f.len()));
                        let row = row_h();
                        // One row more than there are: the titles', and room for the bar below.
                        px(row * (n.clamp(3, SHOWN) as f32 + 1.0)
                            + if kit::in_terminal() { row } else { 14.0 })
                    })
                    .row_height(px(row_h()))
                    .font_size(px(kit::metrics().small + 1.0))
                    .column_selectable(false)
                    .movable_columns(false)
                    .columns(
                        columns(of)
                            .iter()
                            .map(|(key, _, width, number)| {
                                let mut c = DataTableColumn::default();
                                c.key = (*key).into();
                                c.title = Some(heading(key).into());
                                c.width = Some(px(*width));
                                c.sortable = true;
                                if *number {
                                    c.align = DataTableAlign::End;
                                    // Else a number touches the text of the next column
                                    // ("4" and "503" read as 4503).
                                    c.cell_class = Some("pr-4".into());
                                    c.header_class = Some("pr-4".into());
                                }
                                if *key == "key" {
                                    c.grow = Some(1.0);
                                }
                                c
                            })
                            .collect::<Vec<_>>(),
                    )
                    .sort(move || {
                        let q = query.get();
                        let c = columns(of).iter().find(|c| c.1 == q.sort)?;
                        let mut s = DataTableSort::default();
                        s.key = c.0.into();
                        s.direction = if q.descending {
                            DataTableSortDirection::Descending
                        } else {
                            DataTableSortDirection::Ascending
                        };
                        Some(s)
                    })
                    .on_sort_change(move |s: &Option<DataTableSort>| {
                        let (sort, descending) = sorted(of, s.as_ref(), &first);
                        query.update(|q| {
                            q.sort = sort;
                            q.descending = descending;
                        });
                    })
                    .row_count(move || {
                        Some(found.with(|f| f.as_ref().map_or(0, |f| f.len() as u32)))
                    })
                    .data_start(move || view_at.get().0)
                    .data(move || {
                        let (a, b) = view_at.get();
                        let lines = found
                            .get()
                            .map(|f| f.lines(&md.rows.0, a as usize, b as usize))
                            .unwrap_or_default();
                        columns(of)
                            .iter()
                            .fold(DataTableRows::new(lines.len()), |rows, (key, ..)| {
                                rows.texts(key, lines.iter().map(|l| cell(l, key)))
                            })
                    })
                    .on_visible_rows_change(move |r: &DataTableRange| {
                        let (a, b) = view_at.get_untracked();
                        let last =
                            found.with_untracked(|f| f.as_ref().map_or(0, |f| f.len() as u32));
                        if r.start < a || r.end.min(last) > b {
                            view_at.set((r.start.saturating_sub(AHEAD), r.end + AHEAD));
                        }
                    })
                    .on_selection_change(move |s: &Option<DataTableSelection>| {
                        let row = s.as_ref().and_then(|s| s.row);
                        opened.set(row.and_then(|r| {
                            found.with_untracked(|f| f.as_ref()?.op_id(&mo.rows.0, r as usize))
                        }));
                    })
                    .empty(view().p_2().child(small(tr("evidence.none"))))
                    .into_element()
            })
        }))
        .child(dynamic(move || {
            let o = opened.get();
            let m = mw.clone();
            untracked(move || match o {
                None => small(tr("evidence.pick")).into_element(),
                Some(op) => match m.waterfall(op) {
                    Some(w) => waterfalls(&[w], "evidence-waterfall").into_element(),
                    None => small(tr("evidence.no_operation")).into_element(),
                },
            })
        }))
}

/// `12,345`: how many rows there are exactly (the page's counts are rounded, `12.3k`).
fn exact(n: usize) -> String {
    let d = n.to_string();
    let mut s = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            s.push(',');
        }
        s.push(c);
    }
    s
}

fn row_h() -> f32 {
    if kit::in_terminal() {
        16.0
    } else {
        26.0 * font_scale().max(1.0)
    }
}

/// Operations or requests, which kind, which outcome, and part of the key.
fn controls(m: &Rc<ProfileModel>, query: Signal<Query>) -> View {
    let (verbs, apis) = (
        m.verbs.iter().map(|v| v.verb.clone()).collect::<Vec<_>>(),
        m.apis.iter().map(|a| a.api.clone()).collect::<Vec<_>>(),
    );
    let only = |of: Of| {
        let mut v = vec![
            (Only::All, "evidence.all"),
            (Only::Failed, "evidence.only_failed"),
            (Only::Throttled, "evidence.only_throttled"),
            (Only::Retried, "evidence.only_retried"),
        ];
        if of == Of::Requests {
            v.push((Only::Dialed, "evidence.only_dialed"));
        }
        v
    };
    let of = computed(move || query.with(|q| q.of));
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(segmented(
            vec![
                (Of::Operations, tr("evidence.operations").into()),
                (Of::Requests, tr("evidence.requests").into()),
            ],
            move || query.with(|q| q.of),
            move |of| {
                query.update(|q| {
                    if q.of != of {
                        // A verb is no API, and only requests open connections.
                        *q = Query {
                            of,
                            key: std::mem::take(&mut q.key),
                            only: if q.only == Only::Dialed {
                                Only::All
                            } else {
                                q.only
                            },
                            ..Query::default()
                        };
                    }
                });
            },
        ))
        .child(dynamic(move || {
            let of = of.get();
            let kinds = match of {
                Of::Operations => verbs.clone(),
                Of::Requests => apis.clone(),
            };
            untracked(move || {
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        select()
                            .items(
                                std::iter::once(SelectItem::new("", tr("evidence.every_kind")))
                                    .chain(kinds.into_iter().map(|k| SelectItem::new(k.clone(), k)))
                                    .collect::<Vec<_>>(),
                            )
                            .value(move || {
                                Some(query.with(|q| q.kind.clone().unwrap_or_default()).into())
                            })
                            .on_change(move |v: &Option<SharedString>| {
                                let kind = v.as_deref().filter(|v| !v.is_empty());
                                query.update(|q| q.kind = kind.map(str::to_owned));
                            })
                            .accessibility_label(tr("evidence.kind"))
                            .popup_class(POPUP_CLASS)
                            .item_class(ITEM_CLASS)
                            .trigger(popup_face("evidence-kind", move || {
                                query
                                    .with(|q| q.kind.clone())
                                    .map_or_else(|| tr("evidence.every_kind").into(), Into::into)
                            }))
                            .w(px(168.0)),
                    )
                    .child(segmented(
                        only(of)
                            .into_iter()
                            .map(|(o, k)| (o, tr(k).into()))
                            .collect(),
                        move || query.with(|q| q.only),
                        move |o| query.update(|q| q.only = o),
                    ))
                    .into_element()
            })
        }))
        .child(
            field(
                "evidence-key",
                tr("evidence.key"),
                tr("evidence.key"),
                move || query.with(|q| q.key.clone()),
                move |t| query.update(|q| q.key = t),
            )
            .w(px(200.0)),
        )
}

/// A panel under what was pressed: what it lists, Close, and the table.
pub fn panel(
    m: &Rc<ProfileModel>,
    title: String,
    first: Query,
    id: &'static str,
    close: impl Fn() + 'static,
) -> View {
    kit::panel()
        .p_3()
        .gap_2()
        .mt_1()
        .border_color(move || theme().border)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(kit::strong(title).flex_1().min_w(px(0.0)))
                .child(kit::btn(tr("drill.close"), || kit::Kind::Plain, close)),
        )
        .child(table(m.clone(), first, || None, false, id))
}
