//! The sidebar (design app-native "Structure"): the runs, newest first, grouped under their
//! operator, on the window's sidebar material where the platform has one. The runs are one
//! list for the keyboard and for screen readers (a listbox of options, one stop of Tab): ↑/↓
//! move the selection, Shift extends it, Home/End go to the ends, typing a run's id, operator
//! or workload finds it, Delete (⌘⌫ on macOS) asks to delete, Return opens. A press selects a
//! run; with the platform's modifier it adds or removes one, with Shift it extends the
//! selection; a secondary press opens the run's context menu and marks the row it acts on.
//! Its width follows a drag of its edge and is remembered. A running job is the first row,
//! with its progress.

use nsh_base::{HandleEdge, resize_handle, theme};
use nsh_core::element::{ListLayout, ViewableItems, os};
use nsh_core::geometry::Percentage;
use nsh_core::keymap::When;
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_core::{ListViewport, Viewability};

use super::shell::{bar_h, fill};
use crate::ui::data::RunRow;
use crate::ui::fmt;
use crate::ui::i18n::{tr, tr_dyn};
use crate::ui::icons::Icon;
use crate::ui::kit::{self, Kind, Tone, btn, caption, dot, small, tool_btn};
use crate::ui::menus;
use crate::ui::store::{Dialog, Move, SIDEBAR_MAX, SIDEBAR_MIN, Select, Store};

/// Whether the sidebar is drawn on the window's material (macOS's vibrancy, Windows 11's
/// Mica); elsewhere it paints the theme's sidebar colour.
pub fn on_material() -> bool {
    !kit::in_terminal()
        && match os() {
            Os::MacOs => true,
            Os::Windows => kit::mica(),
            _ => false,
        }
}

pub fn sidebar(s: Store) -> View {
    let term = kit::in_terminal();
    let material = on_material();
    let list_ref = element_ref();
    let focused = signal(false);
    // The cursor's row, which screen readers read as ↑/↓ move it.
    let active = signal(None::<ElementRef>);
    keys(s, focused);
    untracked(|| s.list.set(Some(list_ref)));
    view()
        .w(move || px(width(s)))
        .flex_shrink_0()
        .min_h(px(0.0))
        .border_r_1()
        .border_color(move || theme().border)
        .bg(move || {
            if material {
                transparent_black().into()
            } else {
                theme().sidebar
            }
        })
        .test_id("sidebar")
        .child(top(s))
        .child(
            scroll().flex_1().min_h(px(0.0)).child(
                view()
                    .px(px(if term { 0.0 } else { 8.0 }))
                    .pb_3()
                    .child(live(s))
                    .child(
                        view()
                            .role(AccessibilityRole::Listbox)
                            .label(tr("side.runs"))
                            .focusable(true)
                            .element_ref(&list_ref)
                            .test_id("sidebar-list")
                            .accessibility_active_descendant(move || active.get())
                            .on_focus(move || {
                                focused.set(true);
                                s.list_focused.set(true);
                            })
                            .on_blur(move || {
                                focused.set(false);
                                s.list_focused.set(false);
                            })
                            // Shift+F10 or the Menu key: the context menu of the cursor's row.
                            .on_context_menu(move |_: &ContextMenuEvent| {
                                if let Some(id) = s.cursor.get_untracked() {
                                    menus::run_context(s, &id);
                                }
                            })
                            .child(list(s, list_ref, focused, active)),
                    ),
            ),
        )
        .child(edge(s))
}

/// The sidebar's width, points.
pub fn width(s: Store) -> f32 {
    let w = s.sidebar_w.get();
    if kit::in_terminal() {
        term_cols(w, nsh_core::element::window().width.0) * 8.0
    } else {
        w
    }
}

/// The sidebar's columns in a terminal `window` points wide: the width it was dragged to, and at
/// most about a third of a narrow terminal, so the page stays readable.
fn term_cols(dragged: f32, window: f32) -> f32 {
    let most = (window / 8.0 * 0.35).floor().clamp(16.0, 48.0);
    (dragged / 8.0).round().max(22.0).min(most)
}

/// The keys of the list while it has the keyboard focus (never while a field edits).
fn keys(s: Store, focused: Signal<bool>) {
    effect(move || {
        if !focused.get() {
            return;
        }
        let bind = |k: &str, f: Box<dyn Fn()>| {
            on_key_with(
                k,
                KeyOptions {
                    when: When::NotEditing,
                    repeat: true,
                    for_focus: true,
                    ..Default::default()
                },
                move |_| f(),
            );
        };
        bind("up", Box::new(move || s.move_cursor(Move::Prev, false)));
        bind("down", Box::new(move || s.move_cursor(Move::Next, false)));
        bind(
            "shift+up",
            Box::new(move || s.move_cursor(Move::Prev, true)),
        );
        bind(
            "shift+down",
            Box::new(move || s.move_cursor(Move::Next, true)),
        );
        bind("home", Box::new(move || s.move_cursor(Move::First, false)));
        bind("end", Box::new(move || s.move_cursor(Move::Last, false)));
        bind(
            "shift+home",
            Box::new(move || s.move_cursor(Move::First, true)),
        );
        bind(
            "shift+end",
            Box::new(move || s.move_cursor(Move::Last, true)),
        );
        for k in ["enter", "space"] {
            bind(
                k,
                Box::new(move || s.show_selection(s.selection.get_untracked())),
            );
        }
        bind(
            if menus::mac() {
                "mod+backspace"
            } else {
                "delete"
            },
            Box::new(move || s.ask_delete(s.selection.get_untracked())),
        );
        // Type-select: whatever a key types (any letter, in either case, digits,
        // punctuation), as the platforms' lists find their items.
        on_key_char(
            KeyOptions {
                repeat: true,
                ..Default::default()
            },
            move |typed: &str| {
                for c in typed.chars().flat_map(char::to_lowercase) {
                    s.type_select(c);
                }
            },
        );
    });
}

/// The sidebar's trailing edge: dragged, it resizes the sidebar (the width is saved when the
/// drag ends).
fn edge(s: Store) -> impl IntoElement {
    let from = stored(0.0_f32);
    resize_handle()
        .edge(HandleEdge::Trailing)
        .accessibility_label(tr("side.resize"))
        .on_drag_start(move || {
            from.replace(s.sidebar_w.get_untracked());
        })
        .on_drag_move(move |o: &Points| {
            let w = (from.with(|f| *f) + o.0).clamp(SIDEBAR_MIN, SIDEBAR_MAX);
            s.sidebar_w.set(w);
        })
        .on_drag_end(move |o: &Points| {
            let w = (from.with(|f| *f) + o.0).clamp(SIDEBAR_MIN, SIDEBAR_MAX);
            s.sidebar_w.set(w);
            s.persist();
        })
        .child(view().w(px(1.0)).h_full())
}

/// The sidebar's top: room for the window's controls, the sidebar toggle at its end.
fn top(s: Store) -> View {
    view()
        .flex_row()
        .items_center()
        .h(move || px(bar_h()))
        .flex_shrink_0()
        .pl(move || px(nsh_core::element::desktop::title_bar().left.0.max(8.0)))
        .pr(px(8.0))
        .window_drag(true)
        .child(view().flex_1())
        .child(
            tool_btn(Icon::Sidebar, tr("menu.hide_sidebar"), move || {
                s.sidebar.set(false)
            })
            .test_id("sidebar-hide"),
        )
}

/// The running job (a run being measured), with its progress.
fn live(s: Store) -> impl IntoElement {
    dynamic(move || {
        let st = s.run_state.get().filter(|st| st.outcome.is_none());
        let operator = s.running_label.get();
        untracked(|| {
            st.map(|st| {
                let frac = if st.total_s > 0.0 {
                    (st.elapsed_s / st.total_s).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let phase = if st.cleaning {
                    "phase.cleanup".to_owned()
                } else {
                    format!(
                        "phase.{}",
                        st.phase.map(|p| p.label()).unwrap_or("preparing dataset")
                    )
                };
                view()
                    .test_id("live-run")
                    .child(group_header(tr("side.running")))
                    .child(
                        view()
                            .gap(px(4.0))
                            .px(px(8.0))
                            .py(px(8.0))
                            .rounded(px(6.0))
                            .bg(move || theme().accent)
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(dot(|| Tone::Ok))
                                    .child(
                                        text(operator.clone())
                                            .text_size(px(kit::metrics().body))
                                            .number_of_lines(1)
                                            .flex_1()
                                            .min_w(px(0.0)),
                                    ),
                            )
                            .child(
                                small({
                                    let phase = tr_dyn(&phase).unwrap_or(tr("phase.measuring"));
                                    // No numbers before anything is measured.
                                    if st.ops_per_s > 0.0 {
                                        format!(
                                            "{phase} · {}/s · p99 {}",
                                            fmt::compact(st.ops_per_s),
                                            fmt::dur_ms(st.p99_ms)
                                        )
                                    } else {
                                        phase.to_owned()
                                    }
                                })
                                .tabular_nums()
                                .number_of_lines(1),
                            )
                            .child(kit::meter(frac, "series-a").h(px(4.0)))
                            .child((!kit::in_terminal()).then(|| {
                                crate::ui::chart::sparkline(22.0, move || {
                                    s.run_state.with(|st| {
                                        st.as_ref().map(|s| s.spark.clone()).unwrap_or_default()
                                    })
                                })
                            })),
                    )
            })
        })
    })
}

/// One row of the sidebar's list: an operator's heading, or a run (its place among the runs).
#[derive(Clone, PartialEq)]
enum Item {
    Group(String),
    Run(RunRow, usize),
}

impl Item {
    fn key(&self) -> (&str, bool) {
        match self {
            Item::Group(op) => (op, false),
            Item::Run(r, _) => (&r.id, true),
        }
    }
}

/// The runs grouped under their operator, newest group first: a virtualized list, so only the
/// rows near the viewport are made however long the history is. The cursor's row is brought
/// into view, once, when it is not wholly there.
fn list(
    s: Store,
    list_ref: ElementRef,
    focused: Signal<bool>,
    active: Signal<Option<ElementRef>>,
) -> impl IntoElement {
    let items = computed(move || {
        let runs = s.runs.get();
        let mut groups: Vec<(String, Vec<RunRow>)> = Vec::new();
        for r in crate::ui::data::sidebar_order(&runs) {
            match groups.iter_mut().find(|g| g.0 == r.operator) {
                Some(g) => g.1.push(r),
                None => groups.push((r.operator.clone(), vec![r])),
            }
        }
        let mut items = Vec::with_capacity(runs.len() + groups.len());
        let mut n = 0;
        for (op, rows) in groups {
            items.push(Item::Group(op));
            for r in rows {
                n += 1;
                items.push(Item::Run(r, n));
            }
        }
        std::rc::Rc::new(items)
    });
    let rows = element_ref();
    let visible = stored(None::<(usize, usize)>);
    let pending = stored(None::<usize>);
    let scroll_to = move |at: usize, (first, last): (usize, usize)| {
        if !(first..=last).contains(&at) {
            let to = if at < first { 0.0 } else { 1.0 };
            rows.scroll_to_index(at as u32, Percentage(to), px(0.0), false);
        }
    };
    effect(move || {
        let Some(id) = s.cursor.get() else { return };
        let at = items.with(|v| {
            v.iter()
                .position(|i| matches!(i, Item::Run(r, _) if r.id == id))
        });
        untracked(|| {
            if let Some(at) = at {
                match visible.with(|v| *v) {
                    Some(v) => scroll_to(at, v),
                    None => {
                        pending.replace(Some(at));
                    }
                }
            }
        });
    });
    let empty = computed(move || s.runs.with(|r| r.is_empty()) && !s.running());
    dynamic(move || {
        if empty.get() {
            return untracked(|| empty_state(s).into_element());
        }
        nsh_core::element::list(
            move || items.with(|v| v.len()),
            move |at| {
                dynamic(move || {
                    let i = at.index();
                    let (item, total) = items.with(|v| {
                        let total = v.iter().filter(|i| matches!(i, Item::Run(..))).count();
                        (v.get(i).cloned(), total)
                    });
                    untracked(|| match item {
                        Some(Item::Group(op)) => group_header(op).into_element(),
                        Some(Item::Run(r, n)) => {
                            row(s, r, n, total, list_ref, focused, active).into_element()
                        }
                        None => view().into_element(),
                    })
                })
            },
        )
        .key_at(move |i| {
            items.with(|v| {
                v.get(i).map(|i| {
                    let (k, run) = i.key();
                    (k.to_owned(), run)
                })
            })
        })
        .viewport(ListViewport::Parent)
        .estimated_item_size(px(if kit::in_terminal() { 16.0 } else { 40.0 }))
        .viewability(Viewability {
            item_visible_threshold: Some(Percentage(0.995)),
            ..Viewability::default()
        })
        .on_viewable_items_change(move |v: &ViewableItems| {
            visible.replace(v.viewable);
            if let Some(v) = v.viewable
                && let Some(at) = pending.replace(None)
            {
                scroll_to(at, v);
            }
        })
        .element_ref(&rows)
        .into_element()
    })
}

fn group_header(label: impl Into<SharedString>) -> View {
    let label = label.into();
    view()
        .role(AccessibilityRole::Header)
        .accessibility_level(2)
        .label(label.clone())
        .px(px(8.0))
        .pt(px(if kit::in_terminal() { 16.0 } else { 12.0 }))
        .pb(px(4.0))
        .child(caption(label).number_of_lines(1))
}

/// How a selected row looks on this platform: macOS fills it with the accent while the list
/// has the focus in the key window, and with grey otherwise; Windows and GNOME use a subtle
/// fill and an accent pill at the leading edge; in a terminal nsh draws the mark.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    Plain,
    Accent,
    Inactive,
    Subtle,
}

/// How strong a row's secondary text is: 70 % on a plain or subtle row, whole on the accent
/// (macOS's selection, where 70 % read at 3.3:1, under WCAG's 4.5:1).
fn secondary_opacity(look: Look) -> f32 {
    if look == Look::Accent { 1.0 } else { 0.7 }
}

/// One run: its verdict, short id and preset, when it ran, its goodput and p99.
fn row(
    s: Store,
    r: RunRow,
    n: usize,
    total: usize,
    list_ref: ElementRef,
    focused: Signal<bool>,
    active: Signal<Option<ElementRef>>,
) -> View {
    let id = r.id.clone();
    let me = element_ref();
    let cursor_id = id.clone();
    effect(move || {
        if s.cursor.with(|c| c.as_deref() == Some(cursor_id.as_str())) {
            active.set(Some(me));
        }
    });
    let (sel_id, ctx_id, menu_id) = (id.clone(), id.clone(), id.clone());
    let a11y = format!("{} ({n}/{total})", fill("runs.open", &[&id]));
    let selected = computed(move || s.selection.with(|v| v.contains(&sel_id)));
    let marked = computed(move || {
        s.context_row
            .with(|c| c.as_deref() == Some(ctx_id.as_str()))
    });
    let term = kit::in_terminal();
    let mac = menus::mac();
    let look = move || {
        if !selected.get() {
            Look::Plain
        } else if term {
            // nsh marks a selected option there, in colours that read at every depth: a fill of
            // our own under its mark was blue on blue.
            Look::Plain
        } else if mac {
            let key = s.window_focused();
            if key && focused.get() {
                Look::Accent
            } else {
                Look::Inactive
            }
        } else {
            Look::Subtle
        }
    };
    let tone = Tone::of_verdict(r.verdict);
    // A file opened from outside the store is known by its name, a run by its id's last part.
    let short = match std::path::Path::new(&r.id).file_name() {
        Some(name) if name.len() < r.id.len() => name.to_string_lossy().into_owned(),
        _ => r.id.rsplit('-').next().unwrap_or(&r.id).to_owned(),
    };
    view()
        .role(AccessibilityRole::Option)
        .label(a11y)
        .accessibility_state(move || AccessibilityState {
            selected: selected.get(),
            ..Default::default()
        })
        .test_id(&format!("run-{}", r.id))
        .element_ref(&me)
        // The list is one Tab stop: its arrows move between the runs.
        .focusable(false)
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(8.0))
        .py(px(if term { 0.0 } else { 4.0 }))
        .rounded(px(6.0))
        .bg(move || match look() {
            Look::Accent => kit::accent(),
            Look::Inactive => kit::token("selection-inactive")(),
            Look::Subtle => kit::token("selection")(),
            Look::Plain => transparent_black().into(),
        })
        .text_color(move || match look() {
            Look::Accent => theme().primary_foreground,
            _ => theme().foreground,
        })
        .outline(px(if term { 0.0 } else { 2.0 }))
        .outline_color(move || {
            if marked.get() {
                kit::accent()
            } else {
                transparent_black().into()
            }
        })
        // A row under the pointer is lit on Windows and GNOME; macOS's source lists are not.
        .hover(move |st| {
            st.bg(move || match look() {
                Look::Accent => kit::accent(),
                Look::Inactive => kit::token("selection-inactive")(),
                Look::Subtle => kit::token("selection")(),
                Look::Plain if mac => transparent_black().into(),
                Look::Plain => theme().secondary,
            })
        })
        .on_press(move |e: &PressEvent| {
            let m = e.modifiers;
            let toggle = if menus::mac() { m.cmd } else { m.ctrl };
            let how = if m.shift {
                Select::Extend
            } else if toggle {
                Select::Toggle
            } else {
                Select::Only
            };
            list_ref.focus();
            s.select(&id, how);
        })
        .on_context_menu(move |_: &ContextMenuEvent| menus::run_context(s, &menu_id))
        // Windows' and GNOME's selection: an accent pill at the leading edge.
        .child((!term && !mac).then(|| {
            view()
                .w(px(3.0))
                .h(px(16.0))
                .ml(px(-5.0))
                .rounded_full()
                .bg(move || {
                    if look() == Look::Subtle {
                        kit::accent()
                    } else {
                        transparent_black().into()
                    }
                })
        }))
        .child(dot(move || tone))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    view()
                        .flex_row()
                        .gap(px(8.0))
                        .child(
                            text(short)
                                .text_size(px(kit::metrics().body))
                                .font_weight(FontWeight::MEDIUM)
                                .tabular_nums()
                                .number_of_lines(1),
                        )
                        .child(
                            text(r.preset.clone())
                                .text_size(px(kit::metrics().body))
                                .number_of_lines(1)
                                .opacity(move || secondary_opacity(look()))
                                .flex_1()
                                .min_w(px(0.0)),
                        )
                        .child({
                            let (id, case) = (r.id.clone(), r.case);
                            dynamic(move || {
                                let key = case_key(s, &id, case);
                                untracked(|| {
                                    key.map(|key| {
                                        text(tr(key))
                                            .text_size(px(kit::metrics().small))
                                            .number_of_lines(1)
                                            .opacity(0.85)
                                            .test_id(&format!("case-{id}"))
                                    })
                                })
                            })
                        })
                        // When it ran: a terminal's row has no second line for it (and a very
                        // narrow one no room).
                        .child((term && width(s) >= 24.0 * 8.0).then(|| {
                            let zone = nsh_core::prelude::locale_settings().time_zone;
                            let at = fmt::brief_time(
                                &r.started_at,
                                zone.as_str(),
                                jiff::Timestamp::now(),
                            );
                            text(at)
                                .tabular_nums()
                                .number_of_lines(1)
                                .flex_shrink_0()
                                .opacity(move || secondary_opacity(look()))
                                .test_id(&format!("time-{}", r.id))
                        })),
                )
                .child((!term).then(|| {
                    let locale = nsh_core::prelude::locale_settings();
                    text(format!(
                        "{} · {}/s · {}{}",
                        fmt::local_time(
                            &r.started_at,
                            locale.time_zone.as_str(),
                            locale.short_date_pattern.as_str(),
                            locale.hour_cycle.twelve_hour()
                        ),
                        fmt::compact(r.ops_per_s),
                        fmt::dur_ms(r.p99_ms),
                        if r.partial { " · *" } else { "" }
                    ))
                    .text_size(px(kit::metrics().small))
                    .tabular_nums()
                    .number_of_lines(1)
                    .opacity(move || secondary_opacity(look()))
                })),
        )
}

/// The i18n key of a run's case state (10.0 P4), *proving* while its prove runs.
fn case_key(s: Store, id: &str, case: Option<crate::app::CaseState>) -> Option<&'static str> {
    use crate::app::CaseState;
    if s.proving_run(id) {
        return Some("case.proving");
    }
    Some(match case? {
        CaseState::Found => "case.found",
        CaseState::Proved => "case.proved",
        CaseState::NotHolding => "case.not_holding",
        CaseState::Saved => "case.saved",
        CaseState::Verified => "case.verified",
        CaseState::Observed => "case.observed",
    })
}

/// No runs yet: what to do first.
fn empty_state(s: Store) -> View {
    view()
        .items_center()
        .gap_2()
        .px_3()
        .py(px(32.0))
        .child(
            text(tr("runs.empty"))
                .text_size(px(kit::metrics().body))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().muted_foreground),
        )
        .child(small(tr("runs.empty_hint")).text_center())
        .child(btn(
            tr("runs.profile_lab"),
            || Kind::Primary,
            move || s.dialog.set(Some(Dialog::NewRun)),
        ))
}

#[cfg(test)]
mod tests {
    /// The WCAG contrast of two `#rrggbb` colours.
    fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
        let lum = |c: [f64; 3]| {
            let l = |v: f64| {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * l(c[0]) + 0.7152 * l(c[1]) + 0.0722 * l(c[2])
        };
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    fn hex(theme: &serde_json::Value, mode: &str, name: &str) -> [f64; 3] {
        let h = theme["cssVars"][mode][name].as_str().unwrap();
        let v = |i: usize| f64::from(u8::from_str_radix(&h[i..i + 2], 16).unwrap()) / 255.0;
        [v(1), v(3), v(5)]
    }

    /// §5 native 9: the secondary text of a row selected with the accent (macOS's selection)
    /// reads at 4.5:1 or more in both modes (10.x dimmed it to 70 %: 3.3:1).
    #[test]
    fn secondary_text_on_the_accent_selection_reads() {
        let theme: serde_json::Value = serde_json::from_str(include_str!("../theme.json")).unwrap();
        for mode in ["light", "dark"] {
            let (fg, bg) = (
                hex(&theme, mode, "primary-foreground"),
                hex(&theme, mode, "primary"),
            );
            let a = f64::from(super::secondary_opacity(super::Look::Accent));
            let blended = [0, 1, 2].map(|i| fg[i] * a + bg[i] * (1.0 - a));
            let c = contrast(blended, bg);
            assert!(c >= 4.5, "{mode}: {c:.2}:1");
        }
    }
}
