//! The app's own controls on `nsh_base` (which has behaviour and no look), at the platform's
//! density (design app-native "Look"): macOS's compact 13 pt controls, Windows' and GNOME's
//! taller ones, one cell on a terminal. Sections are spaced, not boxed; headings are sentence
//! case. The views compose only these.

use nsh_base::{button, hover_card, input, switch, theme, toggle, toggle_group};
use nsh_core::element::os;
use nsh_core::platform::Os;
use nsh_core::prelude::*;

use crate::analysis::diagnosis::Severity;
use crate::model::VerdictLevel;
use crate::ui::fmt;

/// A theme token of `theme.json`, falling back to a visibly wrong colour if missing.
pub fn token(name: &'static str) -> impl Fn() -> AdaptiveColor + Copy + 'static {
    move || theme().color(name).unwrap_or(theme().destructive)
}

/// The accent: the colour the user chose in the system's settings (macOS, Windows, GNOME;
/// nsh 0.10), else the theme's primary (the terminal, or a system that names none). The
/// selection, the focus ring and the default button follow it, as native apps' do.
pub fn accent() -> AdaptiveColor {
    accent_color().unwrap_or(theme().primary)
}

/// The resolved colour of a token now (canvas paint).
pub fn paint(name: &'static str) -> Hsla {
    color(token(name)())
}

/// The token of a stage: one colour per stage everywhere (bars, waterfalls, legends).
pub fn stage_token(stage: &str) -> &'static str {
    match stage {
        "queue" => "stage-queue",
        "cache" => "stage-cache",
        "connect" => "stage-connect",
        "upload" | "send" => "stage-upload",
        "server" | "ttfb" => "stage-server",
        "download" | "body" => "stage-download",
        "stall" => "stage-stall",
        "retry" | "backoff" => "stage-retry",
        _ => "stage-client",
    }
}

/// How a value reads: neutral, good, a warning, bad, informational, undecided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Ok,
    Warn,
    Crit,
    Info,
    Inconclusive,
}

impl Tone {
    pub fn color(self) -> AdaptiveColor {
        match self {
            Tone::Neutral => theme().muted_foreground,
            Tone::Ok => token("ok")(),
            Tone::Warn => token("warn")(),
            Tone::Crit => token("crit")(),
            Tone::Info => token("info")(),
            Tone::Inconclusive => token("inconclusive")(),
        }
    }

    pub fn of_verdict(v: VerdictLevel) -> Tone {
        match v {
            VerdictLevel::Ok => Tone::Ok,
            VerdictLevel::Review => Tone::Info,
            VerdictLevel::Attention => Tone::Warn,
            VerdictLevel::Critical => Tone::Crit,
        }
    }

    pub fn of_severity(s: Severity) -> Tone {
        match s {
            Severity::Critical => Tone::Crit,
            Severity::Warning => Tone::Warn,
            _ => Tone::Info,
        }
    }
}

/// Whether the app runs on macOS in a window.
fn mac() -> bool {
    matches!(os(), Os::MacOs) && !in_terminal()
}

/// The terminal did not tell its background: its buttons all take the plain look, which reads on
/// any.
pub static FLAT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the app draws on a terminal grid (character cells).
pub fn in_terminal() -> bool {
    nsh_base::terminal::is_terminal()
}

/// Whether Windows draws Mica behind the window (Windows 11, build 22000 and later): the OS
/// version nsh reports is 10.0 on Windows 10 and 11 alike, so the build is read once from
/// `RtlGetVersion` (`GetVersionEx` lies to unmanifested programs; 10.x spawned `cmd /C ver`
/// on the first render). Never off Windows.
pub fn mica() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
        use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
        static MICA: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *MICA.get_or_init(|| {
            let mut v = OSVERSIONINFOW {
                dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
                ..Default::default()
            };
            // SAFETY: `v` is a valid, writable OSVERSIONINFOW with its size set, as the call
            // requires; it returns STATUS_SUCCESS (0) or leaves `v` as it was.
            let ok = unsafe { RtlGetVersion(&mut v) } == 0;
            ok && v.dwMajorVersion == 10 && v.dwBuildNumber >= 22000
        })
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// A control's least height: the platform's, grown with the user's text size (Windows'
/// "Make text bigger", macOS's and GNOME's text scaling). Controls take it as a minimum and
/// grow with their text, so nothing clips.
pub fn control_h() -> f32 {
    let m = metrics().control_h;
    if in_terminal() {
        m
    } else {
        m * font_scale().max(1.0)
    }
}

fn radius() -> AbsoluteLength {
    px(theme().radius.0).into()
}

/// The platform's sizes: a control's height, the body text and the secondary text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub control_h: f32,
    pub body: f32,
    pub small: f32,
}

/// The sizes of this platform (macOS's 13 pt, Windows' Segoe 14 px, GNOME's 11 pt Cantarell,
/// a terminal's cells).
pub fn metrics() -> Metrics {
    if in_terminal() {
        return Metrics {
            control_h: 16.0,
            body: 13.0,
            small: 12.0,
        };
    }
    match os() {
        Os::MacOs => Metrics {
            control_h: 24.0,
            body: 13.0,
            small: 11.0,
        },
        Os::Windows => Metrics {
            control_h: 32.0,
            body: 14.0,
            small: 12.0,
        },
        _ => Metrics {
            control_h: 34.0,
            body: 14.0,
            small: 12.0,
        },
    }
}

// Typography: the system font at the platform's sizes, tabular numerals.

pub fn body(t: impl IntoReactive<SharedString>) -> Text {
    text(t).text_size(px(metrics().body))
}

pub fn strong(t: impl IntoReactive<SharedString>) -> Text {
    text(t)
        .text_size(px(metrics().body))
        .font_weight(FontWeight::SEMIBOLD)
}

/// The title of what the window shows (a run's id).
pub fn title(t: impl IntoReactive<SharedString>) -> Text {
    text(t)
        .text_size(px(metrics().body + 2.0))
        .font_weight(FontWeight::SEMIBOLD)
}

/// A section's heading: body size, semibold, sentence case; a header of level 2 for screen
/// readers (the run's title is the page's first).
pub fn heading(t: impl IntoReactive<SharedString>) -> Text {
    text(t)
        .text_size(px(metrics().body))
        .font_weight(FontWeight::SEMIBOLD)
        .role(AccessibilityRole::Header)
        .accessibility_level(2)
}

pub fn small(t: impl IntoReactive<SharedString>) -> Text {
    text(t)
        .text_size(px(metrics().small))
        .text_color(move || theme().muted_foreground)
}

/// A label beside a value or above a group (secondary text, medium weight).
pub fn caption(t: impl IntoReactive<SharedString>) -> Text {
    text(t)
        .text_size(px(metrics().small))
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || theme().muted_foreground)
}

pub fn mono(t: impl IntoReactive<SharedString>) -> Text {
    text(t)
        .text_size(px(12.0))
        .font_family(move || {
            theme()
                .font_mono
                .clone()
                .unwrap_or_else(|| "monospace".into())
        })
        .tabular_nums()
}

/// The focus ring: an outline in a window; a reversed band in a terminal (outlines draw
/// nothing there), so the keyboard focus is always visible.
pub fn ring(s: nsh_core::element::StyleRefinement) -> nsh_core::element::StyleRefinement {
    if in_terminal() {
        s.bg(accent).text_color(move || theme().primary_foreground)
    } else {
        s.outline(px(2.0)).outline_color(accent)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The default action (filled accent).
    Primary,
    /// A bordered push button.
    Plain,
    /// A destructive action.
    Danger,
    /// Borderless (toolbars, inline links).
    Ghost,
}

/// The app's push button; its accessible label is its label. `kind` may follow state (Run ⇄
/// Stop stays one element, so the keyboard focus stays on it).
pub fn btn(
    label: impl IntoReactive<SharedString>,
    kind: impl Fn() -> Kind + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    let label = label.into_reactive();
    let a11y = label.clone();
    // On a terminal of unknown background nsh draws a tone's label in the accent, on the accent.
    let kind = move || match kind() {
        Kind::Primary | Kind::Danger if FLAT.load(std::sync::atomic::Ordering::Relaxed) => {
            Kind::Plain
        }
        kind => kind,
    };
    let bg = move || match kind() {
        Kind::Primary => accent(),
        Kind::Danger => theme().destructive,
        Kind::Plain => theme().background,
        Kind::Ghost => transparent_black().into(),
    };
    let fg = move || match kind() {
        Kind::Primary | Kind::Danger => theme().primary_foreground,
        Kind::Plain | Kind::Ghost => theme().foreground,
    };
    button()
        .on_press(on_press)
        .accessibility_label(move || Some(a11y.get()))
        .min_h(px(control_h()))
        .py(px(if in_terminal() { 0.0 } else { 2.0 }))
        .px(px(if in_terminal() { 8.0 } else { 12.0 }))
        .flex_shrink_0()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(radius)
        .bg(bg)
        .border_1()
        .border_color(move || match kind() {
            Kind::Plain => theme().input,
            Kind::Ghost => transparent_black().into(),
            _ => bg(),
        })
        // macOS's push buttons neither fade under the pointer nor when pressed (they darken,
        // which the system draws); Windows and GNOME light them.
        .hover(|s| if mac() { s } else { s.opacity(0.88) })
        .active(|s| {
            if mac() {
                s.opacity(0.85)
            } else {
                s.opacity(0.7)
            }
        })
        .focus_visible(ring)
        .disabled_style(|s| s.opacity(0.4))
        .child(
            text(label)
                .text_size(px(metrics().body))
                .number_of_lines(1)
                .text_color(fg),
        )
}

/// A borderless icon button of the toolbar, its label the tooltip and the accessible name.
pub fn tool_btn(
    icon: crate::ui::icons::Icon,
    label: impl IntoReactive<SharedString>,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    let label = label.into_reactive();
    let (a11y, tip) = (label.clone(), label);
    let size = if in_terminal() {
        16.0
    } else {
        28.0 * font_scale().clamp(1.0, 1.5)
    };
    button()
        .on_press(on_press)
        .accessibility_label(move || Some(a11y.get()))
        .w(px(size))
        .h(px(size))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .text_color(move || theme().muted_foreground)
        .hover(|s| s.bg(move || theme().secondary))
        .active(|s| s.opacity(0.7))
        .focus_visible(ring)
        .disabled_style(|s| s.opacity(0.35))
        .child(
            view()
                .size_full()
                .items_center()
                .justify_center()
                .tooltip(text(tip).text_size(px(12.0)))
                .child(crate::ui::icons::icon(icon, 16.0, None)),
        )
}

/// A text field bound to a signal; `id` is its test id, `label` its accessible name.
pub fn field(
    id: &'static str,
    label: impl IntoReactive<SharedString>,
    placeholder: impl Into<String>,
    value: impl Fn() -> String + 'static,
    on_change: impl Fn(String) + 'static,
) -> Input {
    let label = label.into_reactive();
    input()
        .test_id(id)
        .label(move || label.get())
        .value(value)
        .on_change(move |t: &str| on_change(t.to_owned()))
        .placeholder(placeholder.into())
        .placeholder_color(|| color(theme().muted_foreground))
        .caret_color(|| color(accent()))
        .min_h(px(control_h()))
        .px(px(8.0))
        .text_size(px(metrics().body))
        .rounded(radius)
        .border_1()
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .focus(|s| s.border_color(accent))
}

/// An on/off switch; `label` is its accessible name.
pub fn switch_on(
    label: impl IntoReactive<SharedString>,
    on: impl Fn() -> bool + 'static,
    set: impl Fn(bool) + 'static,
) -> impl IntoElement {
    let label = label.into_reactive();
    switch()
        .checked(on)
        .on_change(move |next: &bool| set(*next))
        .accessibility_label(move || Some(label.get()))
        .flex_row()
        .items_center()
        .track_style(|s| {
            s.w(px(30.0))
                .h(px(18.0))
                .p(px(2.0))
                .rounded_full()
                .bg(move || theme().input)
                .checked(|s| s.bg(accent))
        })
        .thumb_style(|s| {
            s.size(px(14.0))
                .rounded_full()
                .bg(move || theme().background)
                .shadow_sm()
                .checked(|s| s.translate_x(px(12.0)))
        })
}

/// A segmented control: `options` are `(value, label)`.
pub fn segmented<T: Copy + PartialEq + 'static>(
    options: Vec<(T, SharedString)>,
    value: impl Fn() -> T + Copy + 'static,
    set: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    // Whole cells in a terminal: half of one cuts a label's last letter.
    let (inset, pad) = if in_terminal() {
        (0.0, 8.0)
    } else {
        (2.0, 12.0)
    };
    let group = toggle_group();
    // Two or three options keep one line; more wrap where there is no room.
    let group = if options.len() <= 3 {
        group.flex_shrink_0()
    } else {
        group.flex_wrap()
    };
    group
        .flex_row()
        .p(px(inset))
        .gap(px(inset))
        .rounded(radius)
        .bg(move || theme().muted)
        .children(options.into_iter().map(move |(key, label)| {
            toggle()
                .pressed(move || value() == key)
                .accessibility_label(label.clone())
                .on_change(move |_: &bool| set(key))
                .flex_shrink_0()
                .px(px(pad))
                .min_h(px((control_h() - 4.0).max(16.0)))
                .justify_center()
                .rounded(radius)
                .bg(move || {
                    if value() == key {
                        theme().background
                    } else {
                        transparent_black().into()
                    }
                })
                .focus_visible(ring)
                .child(
                    text(label)
                        .text_size(px(metrics().body - 1.0))
                        .number_of_lines(1),
                )
        }))
}

/// A grouped surface (a form's fields, a set of numbers): a quiet fill, no border.
pub fn panel() -> View {
    view()
        .rounded(move || px(theme().number("radius-card").unwrap_or(8.0)))
        .bg(move || theme().muted)
        .min_w(px(0.0))
}

/// A section: its heading over its content, set apart by space (and a hairline above), not
/// by a box.
pub fn section(heading_text: impl IntoReactive<SharedString>) -> View {
    let h = heading_text.into_reactive();
    let shown = h.clone();
    view()
        .gap_2()
        .pt(px(if in_terminal() { 0.0 } else { 16.0 }))
        .border_t_1()
        .border_color(move || theme().border)
        .min_w(px(0.0))
        .child(dynamic(move || {
            let t = shown.get();
            untracked(|| (!t.is_empty()).then(|| heading(t.clone())))
        }))
}

/// The first section of a view: no hairline above it.
pub fn section_first(heading_text: impl IntoReactive<SharedString>) -> View {
    section(heading_text).border_t(px(0.0)).pt(px(0.0))
}

/// A verdict or severity: a filled dot and its word, in the tone's colour.
pub fn badge(
    label: impl IntoReactive<SharedString>,
    tone: impl Fn() -> Tone + Copy + 'static,
) -> View {
    view()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .self_start()
        .flex_shrink_0()
        .child(dot(tone))
        .child(
            text(label)
                .text_size(px(metrics().small))
                .font_weight(FontWeight::MEDIUM)
                .number_of_lines(1)
                .text_color(move || tone().color()),
        )
}

/// A small filled dot in a tone's colour (a `●` in a terminal).
pub fn dot(tone: impl Fn() -> Tone + Copy + 'static) -> View {
    if in_terminal() {
        view().child(
            text("●")
                .text_size(px(11.0))
                .text_color(move || tone().color()),
        )
    } else {
        view()
            .w(px(8.0))
            .h(px(8.0))
            .rounded_full()
            .flex_shrink_0()
            .bg(move || tone().color())
    }
}

/// A swatch of a token's colour: a square in a window, a coloured `■` in a terminal.
pub fn swatch(tok: &'static str) -> View {
    if in_terminal() {
        view().child(text("■").text_size(px(11.0)).text_color(token(tok)))
    } else {
        view().w(px(8.0)).h(px(8.0)).rounded(px(2.0)).bg(token(tok))
    }
}

/// A label with what it means in place: resting the pointer on it opens a card with the
/// glossary's line, `term.{key}` (`finding.{code}`: what the finding means), which screen readers
/// get as its hint. The label alone when there is none.
pub fn term(label: Text, key: &str) -> AnyElement {
    let meaning = match key.strip_prefix("finding.") {
        Some(code) => crate::ui::i18n::tr_dyn(&format!("meaning.{code}")),
        None => crate::ui::i18n::tr_dyn(&format!("term.{key}")),
    };
    let Some(meaning) = meaning else {
        return label.into_element();
    };
    hover_card()
        .offset(px(if in_terminal() { 0.0 } else { 4.0 }))
        .align(nsh_core::overlay::Align::Start)
        .popup_class("bg-popover border border-border rounded-md shadow-lg p-2")
        .trigger(
            view()
                .test_id(&format!("term-{key}"))
                .self_start()
                .min_w(px(0.0))
                .hint(meaning)
                .child(if in_terminal() {
                    label
                } else {
                    label
                        .underline()
                        .text_decoration_dotted()
                        .text_decoration_color(move || theme().muted_foreground)
                        .underline_offset(px(3.0))
                }),
        )
        .child(
            view()
                .test_id("term-card")
                .max_w(px(320.0))
                .child(small(meaning)),
        )
        .into_element()
}

/// A key number: fixed height, never wraps, so values arriving never move the layout.
pub fn tile(
    label: impl IntoElement,
    label_text: &str,
    value: SharedString,
    tone: impl Fn() -> Tone + Copy + 'static,
) -> View {
    let term = in_terminal();
    let (body, small) = if term {
        (8.0, 8.0)
    } else {
        // Wider than a semibold digit and a caption's letter are drawn.
        ((metrics().body + 6.0) * 0.62, metrics().small * 0.6)
    };
    let need = (fmt::columns(&value) as f32 * body).max(fmt::columns(label_text) as f32 * small);
    // Its number and name whole: the row takes another line before it cuts one. A terminal shares
    // a row evenly among what grows, whatever each asks for, so there a tile keeps its own width.
    let w = px((need + 24.0).max(if term { 104.0 } else { 96.0 }));
    let tile = if term {
        view().flex_none().w(w)
    } else {
        view().flex_1().min_w(w)
    };
    tile.h(px(if term { 48.0 } else { 56.0 }))
        .justify_center()
        .gap(px(2.0))
        .px(px(12.0))
        .child(label)
        .child(
            text(value)
                .text_size(px(metrics().body + 6.0))
                .font_weight(FontWeight::SEMIBOLD)
                .tabular_nums()
                .number_of_lines(1)
                .text_color(move || match tone() {
                    Tone::Neutral => theme().foreground,
                    t => t.color(),
                }),
        )
}

/// The row of tiles: one row when it fits, more when it does not, on a grouped surface.
pub fn tile_row() -> View {
    panel()
        .flex_row()
        .flex_wrap()
        .py(px(if in_terminal() { 0.0 } else { 8.0 }))
}

/// A centred message for an empty pane.
pub fn empty(
    heading: impl IntoReactive<SharedString>,
    detail: impl IntoReactive<SharedString>,
) -> View {
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_2()
        .p_6()
        .child(
            text(heading)
                .text_size(px(metrics().body + 4.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().muted_foreground),
        )
        .child(small(detail).text_center().max_w(px(420.0)))
}

/// The height of a bar (a meter, a stacked share, a waterfall's request): thin in a window,
/// one whole row on a terminal (a bar thinner than a cell rounds to nothing there).
pub fn bar_h(window: f32) -> f32 {
    if in_terminal() { 16.0 } else { window }
}

/// A two-column property row. On a terminal its name wraps (two lines at most) and its value
/// wraps rather than being cut.
pub fn prop(name: impl IntoReactive<SharedString>, value: impl IntoReactive<SharedString>) -> View {
    let term = in_terminal();
    view()
        .flex_row()
        .gap_2()
        .min_w(px(0.0))
        .child(
            view()
                .w(px(if term { 160.0 } else { 180.0 }))
                .flex_shrink_0()
                .child(small(name).number_of_lines(if term { 2 } else { 1 })),
        )
        .child(
            text(value)
                .text_size(px(metrics().small + 1.0))
                .tabular_nums()
                .number_of_lines(if term { 3 } else { 1 })
                .flex_1()
                .min_w(px(0.0))
                .selectable(true),
        )
}

/// A horizontal bar of `ratio` (0–1) in a token's colour, on the muted track; a progress bar
/// of its percentage for screen readers.
pub fn meter(ratio: f64, tok: &'static str) -> View {
    let r = ratio.clamp(0.0, 1.0) as f32;
    let value = nsh_core::AccessibilityValue {
        min: Some(0.0),
        max: Some(100.0),
        now: Some(r * 100.0),
        ..Default::default()
    };
    view()
        .role(AccessibilityRole::Progressbar)
        .accessibility_value(Some(value))
        .flex_1()
        .h(px(bar_h(8.0)))
        .min_w(px(40.0))
        .rounded(px(2.0))
        .bg(move || theme().muted)
        .overflow_hidden()
        .child(view().h_full().w(relative(r)).bg(token(tok)))
}

/// An inline bar beside a table cell's number: `outer` (0–1 of the track) drawn faint and
/// `inner` (0–1) in full over it — a share alone (`inner == outer`), or a p50 inside a p99.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellBar {
    pub inner: f64,
    pub outer: f64,
    pub tok: &'static str,
}

impl CellBar {
    /// One share, 0–1.
    pub fn share(r: f64, tok: &'static str) -> Self {
        Self {
            inner: r,
            outer: r,
            tok,
        }
    }
}

/// The track of an inline bar (points wide).
pub const CELL_BAR_W: f32 = 56.0;

fn cell_bar(b: CellBar) -> View {
    let (inner, outer) = (
        b.inner.clamp(0.0, 1.0) as f32,
        b.outer.clamp(0.0, 1.0) as f32,
    );
    let tok = b.tok;
    view()
        .w(px(CELL_BAR_W))
        .flex_shrink_0()
        .h(px(bar_h(8.0)))
        .rounded(px(2.0))
        .bg(move || theme().muted)
        .overflow_hidden()
        .child(
            view()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .h_full()
                .w(relative(outer))
                .bg(token(tok))
                .opacity(0.35),
        )
        .child(
            view()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .h_full()
                .w(relative(inner))
                .bg(token(tok)),
        )
}

/// A table cell: its text, after an inline bar when it has one.
fn table_cell(c: Col, first: bool, t: String, head: bool, bar: Option<CellBar>) -> View {
    let t = if head {
        caption(t)
    } else if c.numeric {
        text(t).text_size(px(metrics().small + 1.0)).tabular_nums()
    } else {
        text(t).text_size(px(metrics().small + 1.0))
    };
    let v = match bar {
        Some(b) => view()
            .flex_row()
            .items_center()
            .gap_2()
            .min_w(px(0.0))
            .child(cell_bar(b))
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .items_end()
                    .child(t.number_of_lines(1)),
            ),
        None => view().min_w(px(0.0)).child(t.number_of_lines(1)),
    };
    let v = v.role(if head {
        AccessibilityRole::ColumnHeader
    } else {
        AccessibilityRole::Cell
    });
    let v = if first {
        v.flex_1().min_w(px(FIRST_COL_W))
    } else {
        v.w(px(c.width)).flex_shrink_0()
    };
    if c.numeric && bar.is_none() {
        v.items_end()
    } else {
        v
    }
}

/// A column of a [`table_bars`]: its heading, width and whether its cells are numbers (right-aligned,
/// tabular).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Col {
    pub heading: &'static str,
    pub width: f32,
    pub numeric: bool,
}

/// The width a table of `cols` needs: its columns, the gaps between them, and the first one's
/// least.
pub fn table_w(cols: &[Col]) -> f32 {
    let gaps = cols.len().saturating_sub(1) as f32 * col_gap();
    FIRST_COL_W + gaps + cols.iter().skip(1).map(|c| c.width).sum::<f32>()
}

/// The gap between a table's columns.
fn col_gap() -> f32 {
    if in_terminal() { 12.0 } else { 10.0 }
}

/// The least width of a table's first column.
const FIRST_COL_W: f32 = 120.0;

/// A compact table: a heading row, then one hairline-separated row per item. The first column
/// takes the room left; the others have their widths. It scrolls sideways when the window is
/// narrower than its columns. `bars[row][col]` draws an inline bar beside that cell's number (a
/// row or column without an entry has none); a column with bars needs room for one
/// ([`CELL_BAR_W`]).
pub fn table_bars(
    cols: &[Col],
    rows: Vec<Vec<String>>,
    bars: Vec<Vec<Option<CellBar>>>,
) -> impl IntoElement {
    let cols: Vec<Col> = cols.to_vec();
    let total = table_w(&cols);
    let row =
        |cells: Vec<String>, bars: Vec<Option<CellBar>>, head: bool, cols: &[Col]| {
            view()
                .role(AccessibilityRole::Row)
                .flex_row()
                .items_center()
                .gap(px(col_gap()))
                .py(px(if in_terminal() { 0.0 } else { 4.0 }))
                .border_t(px(if head { 0.0 } else { 1.0 }))
                .border_color(move || theme().border)
                .children(cols.iter().zip(cells).enumerate().map(|(i, (c, t))| {
                    table_cell(*c, i == 0, t, head, bars.get(i).copied().flatten())
                }))
        };
    let heads: Vec<String> = cols
        .iter()
        .map(|c| crate::ui::i18n::tr(c.heading).to_owned())
        .collect();
    let mut bars = bars.into_iter();
    scroll().horizontal().min_w(px(0.0)).child(
        view()
            .role(AccessibilityRole::Table)
            .min_w(px(total))
            .child(row(heads, Vec::new(), true, &cols))
            .children(
                rows.into_iter()
                    .map(|r| row(r, bars.next().unwrap_or_default(), false, &cols)),
            ),
    )
}

/// A disclosure: a heading that shows or hides its content (`open`, which the caller keeps).
pub fn disclosure(
    heading_text: impl IntoReactive<SharedString>,
    id: &'static str,
    open: Signal<bool>,
    content: impl Fn() -> View + 'static,
) -> View {
    let h = heading_text.into_reactive();
    let a11y = h.clone();
    section("")
        .child(
            button()
                .on_press(move || open.update(|o| *o = !*o))
                .accessibility_label(move || Some(a11y.get()))
                .test_id(id)
                .flex_row()
                .items_center()
                .gap_2()
                .self_start()
                .rounded(px(4.0))
                .focus_visible(ring)
                .child(dynamic(move || {
                    let icon = if open.get() {
                        crate::ui::icons::Icon::ChevronDown
                    } else {
                        crate::ui::icons::Icon::ChevronRight
                    };
                    untracked(|| {
                        crate::ui::icons::icon(icon, 14.0, Some(|| theme().muted_foreground))
                    })
                }))
                .child(heading(h)),
        )
        .child(dynamic(move || {
            let o = open.get();
            untracked(|| o.then(|| content().gap_3()))
        }))
}

/// A [`table_bars`] whose rows can be pressed: each row is a button (`{id}-{i}`, labelled with its
/// cells) that calls `on_row` with its index, and the row `selected` says is highlighted.
pub fn pressable_table_bars(
    cols: &[Col],
    rows: Vec<Vec<String>>,
    bars: Vec<Vec<Option<CellBar>>>,
    id: &'static str,
    selected: impl Fn() -> Option<usize> + Clone + 'static,
    on_row: impl Fn(usize) + Clone + 'static,
) -> impl IntoElement {
    let cols: Vec<Col> = cols.to_vec();
    let total = table_w(&cols);
    let heads: Vec<String> = cols
        .iter()
        .map(|c| crate::ui::i18n::tr(c.heading).to_owned())
        .collect();
    let head = view()
        .role(AccessibilityRole::Row)
        .flex_row()
        .items_center()
        .gap(px(col_gap()))
        .py(px(if in_terminal() { 0.0 } else { 4.0 }))
        .children(
            cols.iter()
                .zip(heads)
                .enumerate()
                .map(|(i, (c, t))| table_cell(*c, i == 0, t, true, None)),
        );
    let mut bars = bars.into_iter();
    scroll().horizontal().min_w(px(0.0)).child(
        view()
            .role(AccessibilityRole::Table)
            .min_w(px(total))
            .child(head)
            .children(rows.into_iter().enumerate().map(|(i, r)| {
                let on_row = on_row.clone();
                let selected = selected.clone();
                let label = r.join(", ");
                let rb = bars.next().unwrap_or_default();
                button()
                    .on_press(move || on_row(i))
                    .accessibility_label(label)
                    .test_id(&format!("{id}-{i}"))
                    .flex_row()
                    .items_center()
                    .gap(px(col_gap()))
                    .py(px(if in_terminal() { 0.0 } else { 4.0 }))
                    .border_t(px(1.0))
                    .border_color(move || theme().border)
                    .rounded(px(3.0))
                    .bg(move || {
                        if selected() == Some(i) {
                            theme().muted
                        } else {
                            transparent_black().into()
                        }
                    })
                    .hover(|s| s.bg(move || theme().muted))
                    .focus_visible(ring)
                    .children(cols.iter().zip(r).enumerate().map(|(k, (c, t))| {
                        table_cell(*c, k == 0, t, false, rb.get(k).copied().flatten())
                    }))
            })),
    )
}
