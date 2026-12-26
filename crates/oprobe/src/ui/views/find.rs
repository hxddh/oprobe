//! Find (mod+K): one field over what the window can show or do: the findings of the run shown,
//! the app's commands with their shortcuts, and every run. Return goes there.

use nsh_base::{CommandEntry, CommandItem, command, theme};
use nsh_core::prelude::*;

use super::dialogs::ITEM_CLASS;
use crate::ui::i18n::{finding_title, tr};
use crate::ui::kit::{self, body, caption, small};
use crate::ui::menus::{self, Action};
use crate::ui::store::{Page, Store};

pub fn find(s: Store) -> View {
    let items = untracked(|| items(s));
    view()
        .test_id("find")
        .w(px(if kit::in_terminal() {
            60.0 * 8.0
        } else {
            560.0
        }))
        .max_w(relative(1.0))
        .child(
            command()
                .items(items)
                .auto_focus(true)
                .placeholder(tr("find.placeholder"))
                .accessibility_label(tr("find.title"))
                .search_class("w-full py-2 px-1")
                .list_class("max-h-96")
                .item_class(ITEM_CLASS)
                .separator(false)
                .render_group(|g: &nsh_base::CommandGroup| {
                    view()
                        .px(px(8.0))
                        .pt(px(if kit::in_terminal() { 0.0 } else { 8.0 }))
                        .child(caption(g.heading.clone()))
                        .into_element()
                })
                .render_item(|e: &CommandEntry| {
                    view()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .child(
                            body(e.label.clone())
                                .number_of_lines(1)
                                .flex_1()
                                .min_w(px(0.0)),
                        )
                        .child(
                            e.shortcut_label
                                .clone()
                                .map(|k| small(k).text_color(move || theme().muted_foreground)),
                        )
                        .into_element()
                })
                .empty(view().p_2().child(small(tr("find.none"))))
                .on_select(move |id: &SharedString| go(s, id))
                .on_cancel(move || s.dialog.set(None)),
        )
}

/// `finding:CODE`, `do:ACTION` or `run:ID`: what [`go`] reads.
fn items(s: Store) -> Vec<CommandItem> {
    let mut v = Vec::new();
    if let Some(m) = s.current.get() {
        v.extend(m.findings.iter().map(|f| {
            CommandItem::new(format!("finding:{}", f.code), finding_title(&f.code))
                .keywords([f.code.clone()])
                .group(tr("find.findings"))
        }));
    }
    v.extend(Action::ALL.into_iter().filter(|a| a.enabled(s)).map(|a| {
        let i = CommandItem::new(format!("do:{a:?}"), tr(a.label())).group(tr("find.commands"));
        match a.shortcut() {
            Some(k) => i.shortcut(k),
            None => i,
        }
    }));
    v.extend(s.ordered().into_iter().map(|r| {
        CommandItem::new(
            format!("run:{}", r.id),
            format!(
                "{} · {} · {}",
                r.operator,
                crate::ui::fmt::short_time(&r.started_at),
                r.headline
            ),
        )
        .keywords([r.id, r.preset])
        .group(tr("find.runs"))
    }));
    v
}

fn go(s: Store, id: &str) {
    // Before the action: it may open a dialog of its own.
    s.dialog.set(None);
    match id.split_once(':') {
        Some(("run", id)) => s.open_run(id),
        Some(("finding", code)) => {
            s.page.set(Page::Profile);
            s.goto_finding.set(Some(code.to_owned()));
        }
        Some((_, name)) => {
            if let Some(a) = Action::ALL.into_iter().find(|a| format!("{a:?}") == name) {
                menus::act(s, a);
            }
        }
        None => {}
    }
}
