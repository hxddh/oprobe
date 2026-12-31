//! The window (design app-native "Structure"): the sidebar of runs beside the detail of the
//! selection, under one bar that is both the title bar and the toolbar (the system's title bar
//! is hidden; its controls stay where the platform puts them, and the bar is a drag region).
//! The detail is Profile or Operator for one run, Compare for several. Dialogs (New Run,
//! Settings, About) are modal over it; Delete and Quit ask with the system's alert. The window
//! opens where it was left, and files opened from the file manager or dropped on it open. On a
//! terminal the same structure, one cell high.
//!
//! nsh's window model: the app root is an invisible host, so the app declares its one
//! window, `window().id("main")` ([`main_window`]); its attributes, progress, close guard and
//! placement (macOS and Windows) are the window's, and closing it quits the app.

use nsh_base::theme;
use nsh_core::desktop::{Backdrop, ProgressState, QuitMode, WindowAttributes, WindowProgress};
use nsh_core::element::desktop::{
    Window, current_window, on_quit_request, on_reopen, set_quit_mode, title_bar, window,
};
use nsh_core::element::os;
use nsh_core::platform::Os;
use nsh_core::prelude::*;

use crate::ui::i18n::{tr, trf};
use crate::ui::icons::Icon;
use crate::ui::kit::{self, Kind, btn, segmented, small, title, tool_btn};
use crate::ui::menus;
use crate::ui::store::{Dialog, Page, Store, store};

/// The toolbar's height where the platform leaves it to the app: macOS's unified toolbar
/// (52 pt), Windows' title bar with a toolbar (48 px), GNOME's header bar (46 px).
fn platform_bar_h() -> f32 {
    match os() {
        Os::MacOs => 52.0,
        Os::Windows => 48.0,
        _ => 46.0,
    }
}

/// Install window- and app-level effects once per session (outside the language `dynamic`).
pub fn install_app_effects(s: Store) {
    if !kit::in_terminal() {
        menus::install(s);
        // Closing the window quits on every platform (macOS too: the app has one window).
        set_quit_mode(QuitMode::LastWindowClosed);
        on_quit_request(move || s.request_quit());
        // A logout, restart or shutdown asks too (Windows and Linux since nsh 0.8, macOS
        // before): a run or a prove going stops and removes its test data first (9.12).
        nsh_core::element::desktop::set_quit_request_options(
            nsh_core::desktop::QuitRequestOptions::default().system(true),
        );
        // The Dock icon pressed, or the app launched again: its window comes to the front.
        on_reopen(move || s.focus_window());
        s.follow_open_files();
        s.follow_second_instance();
        s.follow_notification_presses();
        install_window_keys(s);
    } else {
        install_terminal_keys(s);
    }
}

pub fn shell() -> impl IntoElement {
    let s = store();
    view()
        .flex_1()
        .min_h(px(0.0))
        .flex_row()
        .on_file_drop(move |e: &FileDropEvent| {
            let promised: Vec<(String, Vec<u8>)> = e
                .files
                .iter()
                .map(|f| (f.name.clone(), f.data.bytes().to_vec()))
                .collect();
            s.open_dropped(&e.uris, &e.links, &promised)
        })
        .on_file_drag_enter(move || s.drag_over.set(true))
        .on_file_drag_leave(move || s.drag_over.set(false))
        .child(dynamic(move || {
            let on = s.sidebar.get();
            untracked(|| on.then(|| super::sidebar::sidebar(s)))
        }))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .bg(move || theme().background)
                .child(toolbar(s))
                .child(notice(s))
                .child(detail(s)),
        )
        // A file dragged over the window: the window says it takes it.
        .child(dynamic(move || {
            let over = s.drag_over.get();
            untracked(|| {
                over.then(|| {
                    view()
                        .absolute()
                        .inset_0()
                        .border(px(3.0))
                        .border_color(move || theme().primary)
                        .rounded(px(6.0))
                        .test_id("drop-target")
                })
            })
        }))
        .child(super::dialogs::settings_window(s))
        .child(super::dialogs::dialogs(s))
}

/// The height of the bar: the platform's title bar (a hidden one keeps its height), else the
/// platform's toolbar height.
pub fn bar_h() -> f32 {
    if kit::in_terminal() {
        return 16.0;
    }
    let t = title_bar().top.0;
    if t > 0.0 {
        t.max(38.0)
    } else {
        platform_bar_h()
    }
}

/// The toolbar over the detail: the sidebar toggle (when the sidebar is hidden), the title and
/// subtitle; Profile/Operator, New Run, Run/Stop and, off macOS, the primary menu.
fn toolbar(s: Store) -> View {
    let term = kit::in_terminal();
    let menu_ref = element_ref();
    view()
        .role(AccessibilityRole::Toolbar)
        .label(tr("app.toolbar"))
        .flex_row()
        .items_center()
        .gap(px(if term { 0.0 } else { 8.0 }))
        .h(move || px(bar_h()))
        .flex_shrink_0()
        .pl(px(if term { 8.0 } else { 12.0 }))
        .pr(px(if term { 0.0 } else { 12.0 }))
        .border_b_1()
        .border_color(move || theme().border)
        .window_drag(true)
        .child(dynamic(move || {
            // The window's own controls (macOS's traffic lights) sit over the sidebar while it
            // shows, else at this bar's leading end.
            let hidden = !s.sidebar.get();
            let lead = if hidden { title_bar().left.0 } else { 0.0 };
            untracked(|| {
                view()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .pl(px(lead))
                    .child(hidden.then(|| {
                        tool_btn(Icon::Sidebar, tr("menu.show_sidebar"), move || {
                            s.sidebar.set(true)
                        })
                        .test_id("sidebar-show")
                    }))
                    .into_element()
            })
        }))
        .child(heading_of(s))
        .child(view().flex_1().min_w(px(8.0)))
        // The page switch and the buttons keep their size: the title gives way.
        .child(view().flex_shrink_0().child(dynamic(move || {
            let one = s.selection.with(|v| v.len() <= 1) && s.current.with(|c| c.is_some());
            untracked(|| {
                one.then(|| {
                    segmented(
                        Page::ALL
                            .iter()
                            .map(|p| (*p, SharedString::from(tr(p.key()))))
                            .collect(),
                        move || s.page.get(),
                        move |p| s.page.set(p),
                    )
                })
            })
        })))
        .child(job_status(s))
        .child(
            tool_btn(Icon::Plus, tr("menu.new_run"), move || {
                s.dialog.set(Some(Dialog::NewRun))
            })
            .test_id("new-run"),
        )
        .child(dynamic(move || {
            let busy = s.running() || s.proving();
            untracked(|| {
                if busy {
                    tool_btn(Icon::Stop, tr("menu.stop"), move || {
                        s.stop_run();
                        s.stop_prove();
                    })
                    .test_id("stop")
                    .into_element()
                } else {
                    tool_btn(Icon::Play, tr("menu.run_again"), move || s.run_again())
                        .disabled(move || s.current.with(|c| c.is_none()))
                        .test_id("run-again")
                        .into_element()
                }
            })
        }))
        .child((term || !menus::mac()).then(|| {
            tool_btn(
                if menus::windows() {
                    Icon::More
                } else {
                    Icon::Menu
                },
                tr("menu.primary"),
                move || {
                    // Under the button, its leading edge (GNOME's and Windows' menu buttons).
                    let at = menu_ref.measure();
                    s.task(async move {
                        let at = at.await.map(|m| {
                            nsh_core::geometry::point(m.page.x, m.page.y + m.frame.size.height)
                        });
                        menus::show_primary(s, at);
                    });
                },
            )
            .element_ref(&menu_ref)
            .test_id("primary-menu")
        }))
        // The window's own controls at the trailing end (Windows, GNOME's layout).
        .child(dynamic(move || {
            let right = title_bar().right.0;
            untracked(|| view().w(px(right)).flex_shrink_0())
        }))
}

/// A terminal of fewer than `columns` beside its sidebar, short of room for the page switch and
/// the buttons: what the sidebar shows too (the run, its progress) is not repeated in the toolbar.
fn cramped(s: Store, columns: f32) -> bool {
    kit::in_terminal() && s.sidebar.get() && nsh_core::element::window().width.0 < columns * 8.0
}

/// The title and subtitle: the run (or how many are compared) and its operator. Not
/// selectable: the bar is the window's drag region (a double press zooms). A terminal too
/// narrow for it beside the buttons leaves it to the sidebar's selected row.
fn heading_of(s: Store) -> impl IntoElement {
    dynamic(move || {
        if cramped(s, 64.0) {
            return None;
        }
        let n = s.selection.with(|v| v.len());
        let cur = s.current.get();
        untracked(|| {
            let (t, sub) = if n >= 2 {
                (trf("compare.of", &[&n]), String::new())
            } else if let Some(m) = cur {
                (
                    m.id.clone(),
                    format!(
                        "{} · {} · {}",
                        m.operator_ref,
                        m.preset,
                        crate::ui::fmt::clock_s(m.window_s)
                    ),
                )
            } else {
                ("oprobe".to_owned(), String::new())
            };
            Some(
                view()
                    .min_w(px(0.0))
                    .flex_shrink(1.0)
                    .child(title(t).number_of_lines(1))
                    .child(
                        (!sub.is_empty() && !kit::in_terminal())
                            .then(|| small(sub).number_of_lines(1)),
                    )
                    .into_element(),
            )
        })
    })
}

/// A running job in the toolbar: its phase and time, and a thin progress bar.
fn job_status(s: Store) -> impl IntoElement {
    dynamic(move || {
        let run = s.run_state.get().filter(|st| st.outcome.is_none());
        let prove = s.proving_state.get();
        if cramped(s, 96.0) {
            return None;
        }
        untracked(|| {
            let (what, frac) = match (&run, &prove) {
                (Some(st), _) => (
                    if st.cleaning {
                        tr("phase.cleanup").to_owned()
                    } else {
                        format!(
                            "{} {}",
                            tr("app.running"),
                            crate::ui::fmt::clock_s(st.elapsed_s)
                        )
                    },
                    (st.total_s > 0.0).then(|| (st.elapsed_s / st.total_s).clamp(0.0, 1.0)),
                ),
                (None, Some(st)) => (
                    st.prove_progress(),
                    (st.total_s > 0.0).then(|| (st.elapsed_s / st.total_s).clamp(0.0, 1.0)),
                ),
                _ => return None,
            };
            // A progress bar for screen readers: its value while it is known.
            let bar = view()
                .role(AccessibilityRole::Progressbar)
                .label(what.clone())
                .accessibility_value(frac.map(|f| nsh_core::AccessibilityValue {
                    min: Some(0.0),
                    max: Some(100.0),
                    now: Some((f * 100.0) as f32),
                    ..Default::default()
                }));
            if kit::in_terminal() {
                // As wide as it needs, and it gives way before the buttons beside it do.
                return Some(
                    view()
                        .test_id("job-status")
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .child(
                            bar.flex_row()
                                .items_center()
                                .min_w(px(0.0))
                                .child(small(what).tabular_nums().number_of_lines(1)),
                        ),
                );
            }
            Some(
                view().test_id("job-status").child(
                    bar.gap(px(4.0))
                        .w(px(152.0))
                        .child(small(what).tabular_nums().number_of_lines(1))
                        .child(frac.map(|f| kit::meter(f, "series-a").h(px(4.0)))),
                ),
            )
        })
    })
}

/// The detail of the selection.
fn detail(s: Store) -> impl IntoElement {
    dynamic(move || {
        let many = s.selection.with(|v| v.len() >= 2);
        let page = s.page.get();
        untracked(|| {
            if many {
                super::compare::compare().into_element()
            } else {
                match page {
                    Page::Profile => super::profile::profile().into_element(),
                    Page::Operator => super::operator::operator().into_element(),
                }
            }
        })
    })
}

/// The notice bar: an alert screen readers read (`Store::say` announces it), with Undo after a
/// Delete, and Run With Saved Operator after a proven change was saved (9.10 Verify).
fn notice(s: Store) -> impl IntoElement {
    dynamic(move || {
        let n = s.notice.get();
        let undo = s.trashed.with(|t| t.is_some());
        let verify = s.saved_offer.with(|o| o.is_some());
        let proof = s.proved_offer.get();
        untracked(|| {
            n.map(|(msg, tone)| {
                view()
                    .role(AccessibilityRole::Alert)
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().muted)
                    .test_id("notice")
                    .child(kit::dot(move || tone))
                    .child(
                        text(msg)
                            .text_size(px(kit::metrics().small + 1.0))
                            .flex_1()
                            .min_w(px(0.0))
                            .selectable(true),
                    )
                    .child(undo.then(|| {
                        btn(tr("app.undo"), || Kind::Plain, move || s.undo_delete())
                            .test_id("notice-undo")
                    }))
                    .child(verify.then(|| {
                        btn(
                            tr("operator.run_saved"),
                            || Kind::Plain,
                            move || s.verify_saved(),
                        )
                        .test_id("notice-verify")
                    }))
                    .child(proof.map(|run| {
                        btn(
                            tr("notify.show"),
                            || Kind::Plain,
                            move || s.show_proof(&run),
                        )
                        .test_id("notice-proof")
                    }))
                    .child(btn(tr("app.dismiss"), || Kind::Ghost, move || s.dismiss()))
            })
        })
    })
}

/// The app's window: its chrome ([`chrome`]), its default size, the running job's progress
/// on the Dock icon or the taskbar button, and the close guard; it opens where it was left on
/// macOS and Windows. `content` is drawn in it, and its ref is kept in the store for the
/// commands that go to it (focus, full screen, attention). On a terminal its content is the
/// screen.
pub fn main_window<E: IntoElements>(s: Store, content: impl Fn() -> E + 'static) -> Window {
    let busy = computed(move || s.running() || s.proving());
    let left = s.window_size.get_untracked().filter(|_| keeps_size());
    let w = window()
        .id("main")
        .title(move || window_title(s))
        .default_size(match left {
            Some(l) => size(px(l.w), px(l.h)),
            None => size(px(1280.0), px(860.0)),
        });
    let w = match left {
        Some(l) if l.maximized => w.default_mode(nsh_core::desktop::WindowMode::Maximized),
        _ => w,
    };
    w
        // On GTK the bounds reported exclude the client-side frame that a restore then
        // includes, so a restored window would shrink by its frame at every start (and
        // Wayland places windows itself).
        .restore_bounds(matches!(os(), Os::MacOs | Os::Windows))
        .attributes(chrome())
        .attributes(move || {
            let mut attrs = WindowAttributes::default();
            attrs.progress = Some(progress(s));
            // The close button does not close the window while a job runs: it asks first.
            attrs.close_on_press = Some(!busy.get());
            attrs
        })
        .on_close_press(move |_| {
            if busy.get_untracked() {
                s.request_quit();
            }
        })
        .content(move || {
            let w = current_window();
            untracked(|| s.window.set(Some(w.clone())));
            if keeps_size() {
                remember_size(s, w);
            }
            content()
        })
}

/// Whether the app remembers the window's size itself: Linux, where the platform's placement
/// is not restored (GTK's client-side frame would shrink a restored window at every start).
fn keeps_size() -> bool {
    !kit::in_terminal() && !matches!(os(), Os::MacOs | Os::Windows)
}

/// Keep the main window's size and whether it is maximized, once it has rested for half a
/// second (a drag of its edge reports every step).
fn remember_size(s: Store, w: nsh_core::element::desktop::WindowRef) {
    let seq = stored(0u64);
    effect(move || {
        let Some(st) = w.state() else { return };
        let maximized = st.mode == nsh_core::desktop::WindowMode::Maximized;
        let size = st.content_bounds.size;
        let next = match (maximized, s.window_size.get_untracked()) {
            // Maximized: the size it comes back to is the one before.
            (true, Some(l)) => crate::ui::store::WindowSize {
                maximized: true,
                ..l
            },
            _ => crate::ui::store::WindowSize {
                w: size.width.0,
                h: size.height.0,
                maximized,
            },
        };
        if st.mode == nsh_core::desktop::WindowMode::FullScreen
            || s.window_size.get_untracked() == Some(next)
        {
            return;
        }
        let n = seq.with(|n| *n + 1);
        seq.replace(n);
        untracked(|| {
            set_timeout(std::time::Duration::from_millis(500), move || {
                if seq.with(|x| *x) == n {
                    s.window_size.set(Some(next));
                    s.persist();
                }
            });
        });
    });
}

/// The window's title: the run shown and its operator (`oprobe` with none; how many runs
/// when several are compared), as the Dock's, the taskbar's and the window list's name.
fn window_title(s: Store) -> String {
    let n = s.selection.with(|v| v.len());
    if n >= 2 {
        return format!("{} — oprobe", trf("compare.of", &[&n]));
    }
    s.current
        .with(|c| {
            c.as_ref()
                .map(|m| format!("{} — {} — oprobe", m.id, m.operator_ref))
        })
        .unwrap_or_else(|| "oprobe".to_owned())
}

/// The window's keys no menu item has: F10 opens the primary menu (GNOME and Windows; a
/// terminal binds its own), F1 the documentation (off macOS, whose Help menu is ⌘?).
fn install_window_keys(s: Store) {
    if menus::mac() {
        return;
    }
    let opts = KeyOptions::default();
    on_key_with("f10", opts, move |_| {
        if !s.modal() {
            menus::show_primary(s, None)
        }
    });
    on_key_with("f1", opts, move |_| {
        let _ = open_url(menus::docs());
    });
}

/// The running job's progress for the Dock icon or the taskbar button.
fn progress(s: Store) -> Option<WindowProgress> {
    let run = s.run_state.get().filter(|st| st.outcome.is_none());
    let prove = s.proving_state.get();
    match (run, prove) {
        (Some(st), _) if st.total_s > 0.0 => {
            let mut p = WindowProgress::default();
            p.value = Some(Percentage(
                (st.elapsed_s / st.total_s).clamp(0.0, 1.0) as f32
            ));
            Some(p)
        }
        (Some(_), _) | (None, Some(_)) => {
            let mut p = WindowProgress::default();
            p.state = ProgressState::Indeterminate;
            Some(p)
        }
        _ => None,
    }
}

/// The window's chrome: the title bar hidden (the toolbar takes its place), the sidebar's
/// material behind the window on macOS (vibrancy) and Windows 11 (Mica).
fn chrome() -> WindowAttributes {
    use nsh_core::desktop::{TitleBarOptions, TitleBarStyle};
    let mut attrs = WindowAttributes::default();
    attrs.min_size = Some(Some(size(px(820.0), px(520.0))));
    let mut bar = TitleBarOptions::default();
    bar.style = TitleBarStyle::Hidden;
    bar.height = Some(px(platform_bar_h()));
    attrs.title_bar = Some(bar);
    if super::sidebar::on_material() {
        attrs.backdrop = Some(if menus::mac() {
            Backdrop::Sidebar
        } else {
            Backdrop::Window
        });
    }
    attrs
}

/// On a terminal there is no OS menu bar: bind the full application shortcut set directly.
/// A terminal without the kitty keyboard protocol sends neither Ctrl+digit, Ctrl+punctuation nor
/// Ctrl+Shift+letter: those have an Alt form, which is the one shown ([`menus::Action::shortcut`]).
fn install_terminal_keys(s: Store) {
    let opts = KeyOptions::default();
    let not_editing = KeyOptions {
        when: nsh_core::keymap::When::NotEditing,
        ..Default::default()
    };
    let free = move || !s.modal();
    on_key_with("ctrl+n", opts, move |_| {
        if free() {
            s.dialog.set(Some(Dialog::NewRun))
        }
    });
    on_key_with("ctrl+r", opts, move |_| {
        if free() {
            s.run_again()
        }
    });
    on_key_with("ctrl+k", opts, move |_| {
        if free() {
            s.dialog.set(Some(Dialog::Find))
        }
    });
    on_key_with("ctrl+o", opts, move |_| {
        if free() {
            s.pick_run_file()
        }
    });
    on_key_with("ctrl+z", not_editing, move |_| {
        if free() {
            s.undo_delete()
        }
    });
    for k in ["ctrl+.", "alt+."] {
        on_key_with(k, opts, move |_| {
            s.stop_run();
            s.stop_prove();
        });
    }
    for k in ["ctrl+shift+s", "alt+s"] {
        on_key_with(k, opts, move |_| {
            if free() {
                s.sidebar.update(|v| *v = !*v)
            }
        });
    }
    for k in ["ctrl+shift+p", "alt+p"] {
        on_key_with(k, opts, move |_| {
            if free()
                && s.selection.with_untracked(|v| v.len() == 1)
                && s.current.with_untracked(|c| c.is_some())
            {
                s.page.set(Page::Operator);
                s.start_prove();
            }
        });
    }
    for k in ["ctrl+shift+c", "alt+c"] {
        on_key_with(k, not_editing, move |_| {
            if free() {
                let ids = s.selection.get_untracked();
                if !ids.is_empty() {
                    s.copy(ids.join(" "));
                }
            }
        });
    }
    for (k, page) in [
        ("ctrl+1", Page::Profile),
        ("alt+1", Page::Profile),
        ("ctrl+2", Page::Operator),
        ("alt+2", Page::Operator),
    ] {
        on_key_with(k, opts, move |_| {
            if free() {
                s.page.set(page)
            }
        });
    }
    for k in ["ctrl+,", "alt+,"] {
        on_key_with(k, opts, move |_| {
            if free() {
                s.open_settings()
            }
        });
    }
    on_key_with("f10", opts, move |_| menus::show_primary(s, None));
    // The content pages from the keyboard wherever the focus is (the sidebar's list keeps
    // Up/Down; Space presses a focused control first).
    for (key, by) in [
        ("pagedown", ScrollBy::Page(1.0)),
        ("pageup", ScrollBy::Page(-1.0)),
        ("space", ScrollBy::Page(1.0)),
        ("shift+space", ScrollBy::Page(-1.0)),
        ("home", ScrollBy::Top),
        ("end", ScrollBy::End),
        ("j", ScrollBy::Rows(1.0)),
        ("k", ScrollBy::Rows(-1.0)),
    ] {
        let o = KeyOptions {
            repeat: true,
            ..not_editing
        };
        on_key_with(key, o, move |_| {
            if free() {
                scroll_content(by)
            }
        });
    }
}

/// The room a page's content has, points wide.
pub fn page_w() -> f32 {
    let s = crate::ui::store::store();
    let window = nsh_core::element::window().width.0;
    let side = if s.sidebar.get() {
        super::sidebar::width(s)
    } else {
        0.0
    };
    let (most, inset) = if kit::in_terminal() {
        (1600.0, 2.0)
    } else {
        (1100.0, 40.0)
    };
    (window - side).min(most) - inset
}

/// The frame of the detail's content: scrolling and inset, its width capped and centred on
/// wide windows.
pub fn page(body: View) -> impl IntoElement {
    let term = kit::in_terminal();
    let pos = ContentScroll {
        to: element_ref(),
        y: signal(0.0),
        h: signal(0.0),
        content_h: signal(0.0),
    };
    CONTENT.with(|c| c.set(Some(pos)));
    cleanup(move || {
        CONTENT.with(|c| {
            if c.get().is_some_and(|x| x.to == pos.to) {
                c.set(None)
            }
        })
    });
    scroll()
        .flex_1()
        .min_h(px(0.0))
        .element_ref(&pos.to)
        .test_id("content")
        // On a terminal the content takes the focus (Tab), and its keys page it (T1).
        .focusable(term)
        .focus_visible(|s| s)
        .on_scroll(move |e: &ScrollEvent| {
            pos.y.set(e.offset.y.0);
            pos.h.set(e.size.height.0);
            pos.content_h.set(e.content_size.height.0);
        })
        .on_layout(move |b: &Bounds<Points>| pos.h.set(b.size.height.0))
        .child(
            view().w_full().items_center().child(
                body.w_full()
                    .px(px(if term { 1.0 } else { 20.0 }))
                    .py(px(if term { 0.0 } else { 20.0 }))
                    .gap(px(if term { 16.0 } else { 20.0 }))
                    .min_w(px(0.0))
                    .max_w(px(if term { 1600.0 } else { 1100.0 })),
            ),
        )
}

/// The scroll view of the detail's content: where it is, so the keys can page it.
#[derive(Clone, Copy)]
struct ContentScroll {
    to: ElementRef,
    y: Signal<f32>,
    h: Signal<f32>,
    content_h: Signal<f32>,
}

thread_local! {
    static CONTENT: std::cell::Cell<Option<ContentScroll>> = const { std::cell::Cell::new(None) };
}

/// How far a key moves the content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollBy {
    /// A screen less one row, down (+1) or up (-1).
    Page(f32),
    /// Three rows down (+1) or up (-1).
    Rows(f32),
    Top,
    End,
}

/// Scroll the detail's content (the terminal's PageUp/PageDown, Space, Home/End, j/k).
pub fn scroll_content(by: ScrollBy) {
    let Some(c) = CONTENT.with(|c| c.get()) else {
        return;
    };
    let row = 16.0;
    let (y, h) = (c.y.get_untracked(), c.h.get_untracked());
    let max = (c.content_h.get_untracked() - h).max(0.0);
    let to = match by {
        ScrollBy::Page(d) => y + d * (h - row).max(row),
        ScrollBy::Rows(d) => y + d * 3.0 * row,
        ScrollBy::Top => 0.0,
        ScrollBy::End => {
            c.to.scroll_to_end(false);
            return;
        }
    };
    // Before the first scroll event the content's height is unknown: let the view clamp.
    let to = if max > 0.0 {
        to.clamp(0.0, max)
    } else {
        to.max(0.0)
    };
    c.y.set(to);
    c.to.scroll_to(nsh_core::geometry::point(px(0.0), px(to)), false);
}

/// `{}` filled in a translated string.
pub fn fill(key: &'static str, args: &[&dyn std::fmt::Display]) -> String {
    trf(key, args)
}

/// What a page shows when it has nothing of its own to show ([`Pane::of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    /// The page's own content (it has a run to show).
    Content,
    /// Nothing yet: the selection is being read, for less than [`crate::ui::store::VEIL_AFTER`].
    Blank,
    /// The selection is still being read: its progress.
    Loading,
    /// Nothing selected: the page's empty state.
    Empty,
}

impl Pane {
    /// The pane of a page with (`has`) or without something to show, while the selection is
    /// being read (`loading`) and has been for a while (`veil`): what shows stays while the
    /// next is read (dimmed once [`crate::ui::store::VEIL_AFTER`] passes), so a quick read changes nothing on
    /// screen but the page.
    pub fn of(has: bool, loading: bool, veil: bool) -> Pane {
        match (has, loading, veil) {
            (true, _, _) => Pane::Content,
            (false, true, true) => Pane::Loading,
            (false, true, false) => Pane::Blank,
            (false, false, _) => Pane::Empty,
        }
    }
}

/// A page with nothing to show for `pane` (not [`Pane::Content`]); `empty` is its empty state.
pub fn idle(pane: Pane, empty: impl FnOnce() -> View) -> View {
    match pane {
        Pane::Loading => loading_state().flex_1().items_center().justify_center(),
        Pane::Blank => view().flex_1(),
        Pane::Empty | Pane::Content => empty(),
    }
}

/// The progress of a read that takes a while: a progress bar screen readers hear (its value
/// unknown) and its word.
fn loading_state() -> View {
    view()
        .role(AccessibilityRole::Progressbar)
        .label(tr("app.loading"))
        .test_id("loading")
        .child(small(tr("app.loading")).number_of_lines(1))
}

/// `content`, dimmed with the read's progress over it while the next selection has been read
/// for longer than [`crate::ui::store::VEIL_AFTER`] (Profile, Operator and Compare alike).
pub fn veiled(s: Store, content: impl IntoElement) -> View {
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .opacity(move || if s.veil.get() { 0.45_f32 } else { 1.0 })
                .child(content),
        )
        .child(dynamic(move || {
            let on = s.veil.get();
            untracked(|| {
                on.then(|| {
                    view()
                        .absolute()
                        .top(px(if kit::in_terminal() { 0.0 } else { 12.0 }))
                        .right(px(if kit::in_terminal() { 1.0 } else { 20.0 }))
                        .px(px(if kit::in_terminal() { 1.0 } else { 12.0 }))
                        .py(px(if kit::in_terminal() { 0.0 } else { 4.0 }))
                        .rounded(px(12.0))
                        .bg(move || theme().popover)
                        .border_1()
                        .border_color(move || theme().border)
                        .child(loading_state())
                })
            })
        }))
}
