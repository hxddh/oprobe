//! The app's dialogs (design app-native "Windows and dialogs"): New Run, Find, Settings, About, on
//! a terminal the confirmation before deleting runs (a window asks with the system's alert),
//! and the wait for stopped jobs before the app quits. Each is modal over the window, closed
//! by Escape (the wait before quitting ends by itself); Return anywhere in New Run presses
//! its default button. Buttons follow the platform's order (macOS and GNOME end with the
//! default button, Windows starts with it). On macOS Settings is a window of its own that
//! applies each change at once; elsewhere it is a preferences dialog with a close button.

use nsh_base::{SelectItem, select, theme};
use nsh_core::desktop::WindowKind;
use nsh_core::element::desktop::window;
use nsh_core::element::window as window_size;
use nsh_core::prelude::*;

use super::shell::fill;
use crate::ui::data::PlanView;
use crate::ui::i18n::{Lang, tr, tr_dyn};
use crate::ui::kit::{self, Kind, body, btn, caption, field, mono, panel, segmented, small, title};
use crate::ui::menus;
use crate::ui::store::{Dialog, LAB, PRESETS, PathFor, PlanState, Store};

pub fn dialogs(s: Store) -> impl IntoElement {
    dynamic(move || {
        let d = s.dialog.get();
        untracked(|| {
            d.map(|d| {
                let (label, content) = match &d {
                    Dialog::NewRun => (tr("menu.new_run"), new_run(s)),
                    Dialog::Find => (tr("find.title"), super::find::find(s)),
                    Dialog::Settings => (tr("settings.title"), preferences(s)),
                    Dialog::About => (tr("menu.about"), about(s)),
                    Dialog::Prove => (tr("operator.prove"), prove_plan(s)),
                    Dialog::Path(what) => (path_title(*what), path(s, *what)),
                    Dialog::Delete(ids) => (tr("delete.title"), delete(s, ids.clone())),
                    Dialog::Quitting => (tr("quit.stopping_title"), quitting(s)),
                };
                // The wait before quitting is not cancelled: its jobs are stopped already.
                let closes = d != Dialog::Quitting;
                modal_frame(s, label, content, closes)
            })
        })
    })
}

/// A dialog over the window: dimmed behind, centred, fading in unless the user asked for
/// less motion.
fn modal_frame(s: Store, label: &'static str, content: View, closes: bool) -> impl IntoElement {
    let cancel = move || {
        if closes {
            s.dialog.set(None);
        }
    };
    // Escape cancels wherever the focus is, a field included.
    on_key_with(
        "escape",
        KeyOptions {
            when: nsh_core::keymap::When::Always,
            ..Default::default()
        },
        move |_| cancel(),
    );
    nsh_base::dialog()
        .label(label)
        .animation(if reduce_motion() {
            ModalAnimation::None
        } else {
            ModalAnimation::Fade
        })
        .on_cancel(cancel)
        .child(
            view()
                .flex_1()
                .items_center()
                .justify_center()
                .test_id("dialog-scrim")
                // Black at 30 % in either mode (10.x used the foreground: a dark window grew
                // lighter); none on macOS, whose sheets and dialogs do not dim the window.
                .bg(move || -> AdaptiveColor {
                    let a = if menus::mac() { 0.0 } else { 0.3 };
                    Hsla {
                        h: 0.0,
                        s: 0.0,
                        l: 0.0,
                        a,
                    }
                    .into()
                })
                .child(
                    view()
                        .w(px(if kit::in_terminal() {
                            64.0 * 8.0
                        } else {
                            500.0
                        }))
                        .max_w(relative(0.94))
                        .gap(px(16.0))
                        .p(px(if kit::in_terminal() { 8.0 } else { 20.0 }))
                        .rounded(px(12.0))
                        .border_1()
                        .border_color(move || theme().border)
                        .bg(move || theme().popover)
                        .shadow_lg()
                        .test_id("dialog")
                        .child(content),
                ),
        )
}

/// The Settings window of macOS: open while Settings is, not modal, each change applied at
/// once (no Done); its close button or Escape closes it.
pub fn settings_window(s: Store) -> impl IntoElement {
    dynamic(move || {
        let on = menus::settings_window();
        untracked(|| {
            on.then(|| {
                window()
                    .id("settings")
                    .kind(WindowKind::Dialog)
                    .parent("main")
                    .title(move || tr("settings.title").to_owned())
                    .default_size(size(px(520.0), px(260.0)))
                    .open(move || s.settings_open.get())
                    .on_open_change(move |_| s.settings_open.set(false))
                    .content(move || {
                        view()
                            .flex_1()
                            .p(px(20.0))
                            .bg(move || theme().background)
                            .text_color(move || theme().foreground)
                            .child(settings_body(s))
                    })
            })
        })
    })
}

/// The dialog's buttons, in the platform's order: `(label, kind, action, test id)`, the
/// default button last (first on Windows).
fn buttons(
    cancel: impl Fn() + 'static,
    default: (SharedString, Kind, Box<dyn Fn()>, &'static str),
) -> View {
    buttons_reactive(
        cancel,
        move || default.0.clone(),
        default.1,
        default.2,
        default.3,
    )
}

fn buttons_reactive(
    cancel: impl Fn() + 'static,
    label: impl Fn() -> SharedString + 'static,
    kind: Kind,
    act: Box<dyn Fn()>,
    id: &'static str,
) -> View {
    let ok = btn(label, move || kind, act).test_id(id);
    // Run: busy while a run goes on, and what it does for a screen reader.
    let ok = if id == "run-start" {
        let s = crate::ui::store::store();
        ok.busy(move || s.running()).accessibility_hint(move || {
            Some(SharedString::from(if s.form_is_lab() {
                tr("runs.start_hint")
            } else {
                tr("runs.plan_hint")
            }))
        })
    } else {
        ok
    };
    let no = btn(tr("dialog.cancel"), || Kind::Plain, cancel).test_id("dialog-cancel");
    let row = view()
        .flex_row()
        .justify_end()
        .gap_2()
        .pt(px(4.0))
        .test_id("dialog-buttons");
    if menus::windows() {
        row.child(ok).child(no)
    } else {
        row.child(no).child(ok)
    }
}

/// A labelled row of a form: the label in a fixed column, the control beside it.
/// Its label wraps (two lines at most) rather than being cut at a large text size.
fn form_row(label: &'static str, control: impl IntoElement) -> View {
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .min_w(px(0.0))
        .child(
            view()
                .w(px(if kit::in_terminal() {
                    14.0 * 8.0
                } else {
                    112.0 * font_scale().clamp(1.0, 1.5)
                }))
                .flex_shrink_0()
                .child(caption(tr(label)).number_of_lines(2)),
        )
        .child(view().flex_1().min_w(px(0.0)).child(control))
}

/// A pop-up button's face: its value and a chevron, bordered like a field.
pub(super) fn popup_face(id: &'static str, value: impl Fn() -> SharedString + 'static) -> View {
    view()
        .test_id(id)
        .flex_row()
        .items_center()
        .gap_2()
        .min_h(px(kit::control_h()))
        .px(px(if kit::in_terminal() { 1.0 } else { 8.0 }))
        .rounded(px(6.0))
        .border_1()
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .focus_visible(kit::ring)
        .child(
            text(value)
                .text_size(px(kit::metrics().body))
                .number_of_lines(1)
                .flex_1()
                .min_w(px(0.0)),
        )
        .child(crate::ui::icons::icon(
            crate::ui::icons::Icon::ChevronDown,
            12.0,
            Some(|| theme().muted_foreground),
        ))
}

/// A workload's name, as New Run lists it (its id is what the CLI's `--preset` takes).
fn preset_name(id: &str) -> &'static str {
    tr_dyn(&format!("preset.{id}")).unwrap_or("")
}

pub(super) const POPUP_CLASS: &str = "bg-popover border border-border rounded-md shadow-lg p-1";
pub(super) const ITEM_CLASS: &str = "px-2 py-1 rounded-sm focus:bg-accent selected:font-semibold";

/// The gap between a dialog's rows: none on a terminal too short for them.
fn gap() -> f32 {
    if kit::in_terminal() && window_size().height.0 < 30.0 * 16.0 {
        0.0
    } else {
        16.0
    }
}

/// A dialog's content between its title and its buttons: it scrolls (PageUp and PageDown too)
/// where the window is too low for it, so the buttons are always there.
fn scrolled(content: View, to: ElementRef) -> impl IntoElement {
    // The dialog's frame, title and buttons, and some of the window around them.
    let rest = if kit::in_terminal() {
        7.0 * 16.0
    } else {
        160.0
    };
    let shown = signal(0.0_f32);
    let at = signal(0.0_f32);
    for (key, by) in [("pagedown", 1.0_f32), ("pageup", -1.0)] {
        on_key_with(
            key,
            KeyOptions {
                when: nsh_core::keymap::When::Always,
                repeat: true,
                ..Default::default()
            },
            move |_| {
                let h = shown.get_untracked();
                let y = (at.get_untracked() + by * (h - 16.0).max(16.0)).max(0.0);
                to.scroll_to(nsh_core::geometry::point(px(0.0), px(y)), false);
            },
        );
    }
    scroll()
        .element_ref(&to)
        .test_id("dialog-content")
        .max_h(move || px((window_size().height.0 - rest - 2.0 * gap()).max(48.0)))
        .on_scroll(move |e: &ScrollEvent| at.set(e.offset.y.0))
        .on_layout(move |b: &Bounds<Points>| shown.set(b.size.height.0))
        .child(content.w_full())
}

/// A plan before it is carried out: under way, why it failed, or what it says.
fn plan_view(plan: PlanState) -> AnyElement {
    match plan {
        PlanState::Planning => small(tr("plan.planning")).into_element(),
        PlanState::Failed(e) => body(e)
            .text_color(move || kit::Tone::Crit.color())
            .selectable(true)
            .into_element(),
        PlanState::Ready(p) => plan_summary(&p).into_element(),
    }
}

/// The plan of a prove on a real target, before it starts: the sheet New Run shows.
fn prove_plan(s: Store) -> View {
    on_key("enter", move |_| s.confirm_prove());
    view()
        .gap(move || px(gap()))
        .test_id("prove-plan-dialog")
        .child(title(tr("operator.prove")))
        .child(scrolled(
            view().child(dynamic(move || {
                let plan = s.prove_plan.get();
                untracked(|| plan.map(plan_view))
            })),
            element_ref(),
        ))
        .child(buttons(
            move || s.dialog.set(None),
            (
                SharedString::from(tr("operator.prove")),
                Kind::Primary,
                Box::new(move || s.confirm_prove()),
                "prove-confirm",
            ),
        ))
}

fn path_title(what: PathFor) -> &'static str {
    tr(match what {
        PathFor::Open => "path.open_title",
        PathFor::Save => "path.save_title",
    })
}

/// The path of a file to open or to save to, on a terminal.
fn path(s: Store, what: PathFor) -> View {
    let hint = tr(match what {
        PathFor::Open => "path.open_hint",
        PathFor::Save => "path.save_hint",
    });
    view()
        .gap(move || px(gap()))
        .test_id("path-dialog")
        .child(title(path_title(what)))
        .child(form_row(
            "path.file",
            field(
                "path",
                tr("path.file"),
                "",
                move || s.path.get(),
                move |v| s.path.set(v),
            )
            .auto_focus(true)
            .on_submit(move |_: &str| s.submit_path(what)),
        ))
        .child(small(hint))
        .child(dynamic(move || {
            let e = s.path_error.get();
            untracked(|| {
                e.map(|e| {
                    body(e)
                        .text_color(move || kit::Tone::Crit.color())
                        .test_id("path-error")
                })
            })
        }))
        .child(buttons(
            move || s.dialog.set(None),
            (
                SharedString::from(tr(match what {
                    PathFor::Open => "open.button",
                    PathFor::Save => "case.save",
                })),
                Kind::Primary,
                Box::new(move || s.submit_path(what)),
                "path-ok",
            ),
        ))
}

fn new_run(s: Store) -> View {
    let f = s.form;
    let scenario = move || {
        f.operator
            .get()
            .strip_prefix("lab://")
            .map(str::to_owned)
            .filter(|n| !n.contains(char::is_whitespace))
    };
    // Return anywhere in the dialog presses its default button (a field takes its own).
    on_key("enter", move |_| s.submit_new_run());
    let region = element_ref();
    // The plan comes last: into view, where the form is longer than the window.
    effect(move || {
        if s.plan
            .with(|p| matches!(p, Some(PlanState::Ready(_) | PlanState::Failed(_))))
        {
            untracked(|| {
                set_timeout(std::time::Duration::from_millis(50), move || {
                    region.scroll_to_end(false)
                });
            });
        }
    });
    let form = view()
        .gap(move || px(gap()))
        .child(form_row(
            "runs.operator",
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    field(
                        "run-operator",
                        tr("runs.operator"),
                        tr("runs.operator_hint"),
                        move || f.operator.get(),
                        move |v| f.operator.set(v),
                    )
                    .auto_focus(true)
                    .on_submit(move |_: &str| s.submit_new_run())
                    .flex_1()
                    .min_w(px(0.0)),
                )
                .child(operator_choices(s)),
        ))
        .children(s.reproduces().then(|| {
            form_row(
                "runs.blank",
                small(tr("runs.reproduce_on")).test_id("reproduce-on"),
            )
        }))
        .child(dynamic(move || {
            let sc = scenario();
            untracked(|| {
                sc.and_then(|n| tr_dyn(&format!("lab.{n}")))
                    .map(|t| form_row("runs.blank", small(t)))
            })
        }))
        .child(form_row(
            "runs.preset",
            select()
                .items(
                    PRESETS
                        .iter()
                        .map(|p| SelectItem::new(*p, preset_name(p)))
                        .collect::<Vec<_>>(),
                )
                .value(move || Some(SharedString::from(f.preset.get())))
                .on_change(move |v: &Option<SharedString>| {
                    if let Some(p) = v.as_deref().and_then(|v| PRESETS.iter().find(|p| **p == v)) {
                        f.preset.set(p);
                    }
                })
                .accessibility_label(tr("runs.preset"))
                .popup_class(POPUP_CLASS)
                .item_class(ITEM_CLASS)
                .trigger(popup_face("run-preset", move || {
                    SharedString::from(preset_name(f.preset.get()))
                }))
                .w(px(240.0)),
        ))
        .child(form_row(
            "runs.duration",
            field(
                "run-duration",
                tr("runs.duration"),
                "10s",
                move || f.duration.get(),
                move |v| f.duration.set(v),
            )
            .on_submit(move |_: &str| s.submit_new_run())
            .w(px(88.0)),
        ))
        .child(
            form_row(
                "runs.concurrency",
                field(
                    "run-concurrency",
                    tr("runs.concurrency"),
                    "auto",
                    move || f.concurrency.get(),
                    move |v| f.concurrency.set(v),
                )
                .on_submit(move |_: &str| s.submit_new_run())
                .w(px(88.0)),
            )
            .test_id("row-concurrency"),
        )
        .child(form_row(
            "runs.existing",
            field(
                "run-existing",
                tr("runs.existing"),
                tr("runs.existing_hint"),
                move || f.existing.get(),
                move |v| f.existing.set(v),
            )
            .on_submit(move |_: &str| s.submit_new_run()),
        ))
        .child(dynamic(move || {
            let command = s.replayed_command();
            untracked(|| {
                command.map(|c| {
                    form_row(
                        "runs.again",
                        small(c).selectable(true).test_id("run-again-command"),
                    )
                })
            })
        }))
        .child(small(tr("runs.several")))
        .child(plan_part(s));
    view()
        .gap(move || px(gap()))
        .test_id("new-run-dialog")
        .child(title(tr("dialog.new_run")))
        .child(scrolled(form, region))
        .child(buttons_reactive(
            move || s.dialog.set(None),
            move || {
                let ready = s.form_is_lab() || matches!(s.plan.get(), Some(PlanState::Ready(_)));
                SharedString::from(if ready {
                    tr("runs.start")
                } else {
                    tr("runs.review_plan")
                })
            },
            Kind::Primary,
            Box::new(move || s.submit_new_run()),
            "run-start",
        ))
}

/// The operators to choose from: the lab's scenarios, the config file's operators, the
/// operator files used before, and an operator file to pick.
fn operator_choices(s: Store) -> impl IntoElement {
    const PICK: &str = "\u{1}pick";
    let mut items: Vec<SelectItem> = LAB
        .iter()
        .map(|n| SelectItem::new(format!("lab://{n}"), format!("lab://{n}")).group(tr("runs.lab")))
        .collect();
    items.extend(
        s.configured
            .get_untracked()
            .into_iter()
            .map(|n| SelectItem::new(n.clone(), n).group(tr("runs.configured"))),
    );
    items.extend(
        s.recent
            .get_untracked()
            .into_iter()
            .map(|p| SelectItem::new(p.clone(), p).group(tr("runs.recent"))),
    );
    if !kit::in_terminal() {
        items.push(SelectItem::new(PICK, tr("runs.pick_file")).group(tr("runs.files")));
    }
    select()
        .items(items)
        .value(move || Some(SharedString::from(s.form.operator.get())))
        .on_change(move |v: &Option<SharedString>| match v.as_deref() {
            Some(PICK) => s.pick_operator_file(),
            Some(op) => s.form.operator.set(if op.ends_with(".toml") {
                crate::operator::resolve::quote_operator_arg(op)
            } else {
                op.to_owned()
            }),
            None => {}
        })
        .accessibility_label(tr("runs.choose"))
        .popup_class(format!("{POPUP_CLASS} min-w-64"))
        .item_class(ITEM_CLASS)
        .group_class("px-2 pt-2 pb-1 text-xs text-muted-foreground")
        .trigger(popup_face("run-choices", || {
            SharedString::from(tr("runs.choose"))
        }))
        .w(px(if kit::in_terminal() {
            12.0 * 8.0
        } else {
            104.0
        }))
}

/// The plan of a real target (`App::plan`) before it runs: what it writes, reads and
/// deletes, how long it takes, the budgets that stop it.
fn plan_part(s: Store) -> impl IntoElement {
    dynamic(move || {
        let lab = s.form_is_lab();
        let plan = s.plan.get();
        untracked(|| {
            if lab {
                return None;
            }
            Some(
                view()
                    .test_id("run-plan")
                    .child(match plan {
                        None => small(tr("plan.first")).into_element(),
                        Some(plan) => plan_view(plan),
                    })
                    .into_element(),
            )
        })
    })
}

fn plan_summary(p: &PlanView) -> View {
    let mut v = panel()
        .p(px(if kit::in_terminal() { 0.0 } else { 10.0 }))
        .gap_1()
        .test_id("run-plan-ready")
        .child(caption(tr("plan.title")));
    for t in &p.targets {
        v = v.child(small(t.clone()));
    }
    if let Some((trials, eta)) = p.proof {
        v = v.child(
            body(fill(
                "plan.proof",
                &[&trials, &crate::ui::fmt::clock_s(eta)],
            ))
            .test_id("plan-proof"),
        );
    }
    v = v.child(body(fill(
        if p.proof.is_some() {
            "plan.trial_traffic"
        } else {
            "plan.traffic"
        },
        &[&p.ops, &p.requests, &p.bytes],
    )));
    v = v.child(body(if p.read_only {
        tr("plan.read_only").to_owned()
    } else {
        fill(
            "plan.writes",
            &[&p.written, &p.prefixes.join(", "), &p.deleted],
        )
    }));
    if p.proof.is_none() {
        v = v.child(body(fill("plan.eta", &[&crate::ui::fmt::clock_s(p.eta_s)])));
    }
    v = v.child(body(match &p.budgets {
        Some(b) => fill("plan.budgets", &[b]),
        None => tr("plan.no_budgets").to_owned(),
    }));
    for w in &p.warnings {
        v = v.child(
            small(crate::ui::i18n::core_text(w)).text_color(move || kit::Tone::Warn.color()),
        );
    }
    v
}

/// What Settings shows (the window of macOS and the dialog elsewhere): the language, where
/// runs are stored and the config file. Each change applies at once.
fn settings_body(s: Store) -> View {
    let (dir, config) = (s.data_dir(), s.config_file());
    view()
        .gap(px(14.0))
        .test_id("settings-dialog")
        .child(form_row(
            "settings.language",
            segmented(
                vec![
                    (None, SharedString::from(tr("app.lang_auto"))),
                    (Some(Lang::En), SharedString::from("English")),
                    (Some(Lang::Zh), SharedString::from("简体中文")),
                ],
                move || s.lang_choice.get(),
                move |l| s.set_lang(l),
            ),
        ))
        .child(form_row(
            "settings.data",
            mono(dir).selectable(true).number_of_lines(2),
        ))
        .child(form_row(
            "settings.config",
            mono(config).selectable(true).number_of_lines(2),
        ))
        .child(small(tr("settings.config_hint")))
        .child(form_row(
            "settings.storage",
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_1()
                .child(small(tr("settings.storage_hint")))
                .child(
                    btn(
                        tr("settings.storage_docs"),
                        || Kind::Plain,
                        || {
                            let _ = open_url(crate::util::docs_url("docs/operator.md"));
                        },
                    )
                    .test_id("settings-storage-docs"),
                ),
        ))
}

/// Settings as a preferences dialog (GNOME, Windows; Done on a terminal): a title bar with
/// the close button, the settings below.
fn preferences(s: Store) -> View {
    view()
        .gap(px(16.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .child(view().w(px(28.0)))
                .child(view().flex_1().items_center().child(title(tr(
                    if menus::mac() || menus::windows() {
                        "settings.title"
                    } else {
                        "settings.preferences"
                    },
                ))))
                .child(
                    btn(
                        if kit::in_terminal() {
                            tr("dialog.done")
                        } else {
                            "×"
                        },
                        || Kind::Ghost,
                        move || s.dialog.set(None),
                    )
                    .accessibility_label(tr("dialog.close"))
                    .test_id("dialog-done"),
                ),
        )
        .child(settings_body(s))
}

/// About oprobe (Windows, Linux, a terminal; macOS shows the system's About panel): the
/// version and where to read more.
fn about(s: Store) -> View {
    view()
        .gap(px(12.0))
        .items_center()
        .test_id("about-dialog")
        .child(
            text("oprobe")
                .text_size(px(kit::metrics().body + 8.0))
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(small(fill("about.version", &[&env!("CARGO_PKG_VERSION")])).tabular_nums())
        .child(body(tr("about.tagline")).text_center())
        .child(
            view()
                .flex_row()
                .gap_2()
                .child(btn(
                    tr("about.website"),
                    || Kind::Plain,
                    || {
                        let _ = open_url(menus::HOME);
                    },
                ))
                .child(btn(
                    tr("menu.docs"),
                    || Kind::Plain,
                    || {
                        let _ = open_url(menus::docs());
                    },
                )),
        )
        .child(small(tr("about.license")))
        .child(
            view().flex_row().justify_end().w_full().child(
                btn(
                    tr("dialog.close"),
                    || Kind::Primary,
                    move || s.dialog.set(None),
                )
                .test_id("dialog-done"),
            ),
        )
}

/// One job quitting waits for: what it is doing, or (given up on) what it was doing.
fn left_line(l: &crate::ui::jobs::Left, gave_up: bool) -> String {
    use crate::ui::jobs::JobKind;
    let key = match (l.kind, l.cleaning, gave_up) {
        (JobKind::Run, false, false) => "quit.run_stopping",
        (JobKind::Run, true, false) => "quit.run_cleaning",
        (JobKind::Prove, false, false) => "quit.prove_stopping",
        (JobKind::Prove, true, false) => "quit.prove_cleaning",
        (JobKind::Run, false, true) => "quit.run_left_stopping",
        (JobKind::Run, true, true) => "quit.run_left_cleaning",
        (JobKind::Prove, false, true) => "quit.prove_left_stopping",
        (JobKind::Prove, true, true) => "quit.prove_left_cleaning",
    };
    fill(key, &[&l.label])
}

/// Quitting waits for the jobs it stopped: what each is doing and for how long, then (past
/// `STOP_GRACE`) what was left, with a button to quit anyway. It closes when the app quits.
fn quitting(s: Store) -> View {
    let grace = s.stop_grace().as_secs();
    view()
        .gap(px(12.0))
        .test_id("quit-dialog")
        .child(dynamic(move || {
            let q = s.quitting.get();
            untracked(|| {
                q.map(|q| {
                    let mut v = view().gap(px(8.0)).child(title(tr(if q.gave_up {
                        "quit.gave_up_title"
                    } else {
                        "quit.stopping_title"
                    })));
                    for l in &q.left {
                        v = v.child(body(left_line(l, q.gave_up)).test_id("quit-left"));
                    }
                    if q.gave_up {
                        v.child(
                            body(tr("quit.left_detail"))
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(
                            view().flex_row().justify_end().w_full().child(
                                btn(tr("quit.anyway"), || Kind::Danger, move || s.quit_anyway())
                                    .test_id("quit-anyway"),
                            ),
                        )
                    } else {
                        v.child(
                            small(fill("quit.waited", &[&q.waited_s, &grace]))
                                .test_id("quit-progress"),
                        )
                    }
                })
            })
        }))
}

/// Delete on a terminal (a window asks with the system's alert).
fn delete(s: Store, ids: Vec<String>) -> View {
    let n = ids.len();
    let what = if n == 1 {
        fill("delete.one", &[&ids[0]])
    } else {
        fill("delete.many", &[&n])
    };
    view()
        .gap(px(12.0))
        .test_id("delete-dialog")
        .child(title(what))
        .child(body(tr("delete.detail")).text_color(move || theme().muted_foreground))
        .child(buttons(
            move || s.dialog.set(None),
            (
                SharedString::from(tr("delete.confirm")),
                Kind::Danger,
                Box::new(move || {
                    s.dialog.set(None);
                    s.delete_runs(&ids);
                }),
                "delete-confirm",
            ),
        ))
}
