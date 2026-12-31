//! What the terminal can show: its colour depth from the environment, and its own background
//! and foreground, asked for with OSC 10/11. A terminal that does not answer costs
//! [`PATIENCE`] once, and an answer that comes later is taken out of the input ([`Late`]).

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use nsh_core::platform::ColorScheme;
use nsh_platform_tui::{ColorDepth, TerminalCapabilities};

/// How long a terminal has to answer. Nearly all answer the device attributes asked for last,
/// so this is only waited out by one that answers nothing, or by a slow connection.
#[cfg(unix)]
const PATIENCE: Duration = Duration::from_millis(500);

type Rgb = [u8; 3];

/// The colours a terminal shows, from its environment (`var`).
pub fn depth(var: impl Fn(&str) -> Option<String>) -> ColorDepth {
    let get = |k: &str| var(k).unwrap_or_default();
    let term = get("TERM");
    if term == "dumb" {
        return ColorDepth::Monochrome;
    }
    if term == "linux" {
        return ColorDepth::Ansi16;
    }
    // GNU screen passes the outer terminal's COLORTERM on, and shows no 24-bit colour.
    let screen = term.starts_with("screen") && var("TMUX").is_none();
    let rgb = matches!(get("COLORTERM").as_str(), "truecolor" | "24bit")
        || cfg!(windows)
        || var("WT_SESSION").is_some()
        || term.ends_with("-direct")
        || ["kitty", "alacritty", "wezterm", "ghostty", "foot"]
            .iter()
            .any(|t| term.contains(t));
    if rgb && !screen {
        ColorDepth::TrueColor
    } else if term.contains("256color") {
        ColorDepth::Ansi256
    } else {
        ColorDepth::Ansi16
    }
}

/// What a terminal answered: its foreground and background, and whether it said it was done.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Answer {
    fg: Option<Rgb>,
    bg: Option<Rgb>,
    done: bool,
    /// Ctrl+C was typed meanwhile.
    interrupted: bool,
}

/// `rgb:R/G/B` (one to four hexadecimal digits each) or `rgba:R/G/B/A`.
#[cfg(any(unix, test))]
fn rgb(v: &str) -> Option<Rgb> {
    let v = v.strip_prefix("rgb:").or_else(|| v.strip_prefix("rgba:"))?;
    let mut out = [0; 3];
    let mut parts = v.split('/');
    for c in &mut out {
        let p = parts.next()?;
        let max = (1u32 << (4 * p.len().min(4))) - 1;
        let n = (p.len() <= 4).then(|| u32::from_str_radix(p, 16).ok())??;
        *c = (n * 255 / max.max(1)) as u8;
    }
    Some(out)
}

/// The answers in `b`, what a terminal sent so far.
#[cfg(any(unix, test))]
fn answers(b: &[u8]) -> Answer {
    let mut a = Answer {
        interrupted: b.contains(&3),
        ..Default::default()
    };
    let s = String::from_utf8_lossy(b);
    for (n, to) in [("\x1b]10;", &mut a.fg), ("\x1b]11;", &mut a.bg)] {
        *to = s.split_once(n).and_then(|(_, rest)| {
            let end = rest.find(['\x07', '\x1b'])?;
            rgb(&rest[..end])
        });
    }
    // The device attributes, asked for last: `ESC [ ? … c`.
    a.done = s.split("\x1b[?").skip(1).any(|r| {
        r.find(|c: char| !(c.is_ascii_digit() || c == ';'))
            .is_some_and(|i| r[i..].starts_with('c'))
    });
    a
}

/// Whether `fd`, a terminal, has input within `wait`. With `select`: macOS's `poll` answers at
/// once for a device, whatever it has, and the read after it would wait for a key.
#[cfg(unix)]
fn readable(fd: std::os::fd::RawFd, wait: Duration) -> bool {
    // SAFETY: a zeroed set is an empty one, `fd` is standard input's (far below FD_SETSIZE), and
    // every pointer lives through the call.
    unsafe {
        let mut set: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut set);
        libc::FD_SET(fd, &mut set);
        let mut left = libc::timeval {
            tv_sec: wait.as_secs() as _,
            tv_usec: wait.subsec_micros() as _,
        };
        let none = std::ptr::null_mut();
        libc::select(fd + 1, &mut set, none, none, &mut left) > 0
    }
}

/// Ask the terminal for its colours, in raw mode and before anything else reads its input.
#[cfg(unix)]
fn ask() -> Answer {
    use std::io::{IsTerminal, Write};
    use std::os::fd::AsRawFd;
    let (stdin, mut out) = (std::io::stdin(), std::io::stdout());
    if !stdin.is_terminal() || !out.is_terminal() {
        return Answer {
            done: true,
            ..Default::default()
        };
    }
    let asked = out
        .write_all(b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b[c")
        .and_then(|()| out.flush());
    let until = Instant::now() + PATIENCE;
    let mut got = Vec::new();
    let mut a = Answer::default();
    while asked.is_ok() && !a.done && !a.interrupted {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || !readable(stdin.as_raw_fd(), left) {
            break;
        }
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is as long as said. Not through `Stdin`, which would keep what it reads
        // ahead from the event reader.
        let n = unsafe { libc::read(stdin.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
        got.extend_from_slice(&buf[..n as usize]);
        a = answers(&got);
    }
    a
}

#[cfg(not(unix))]
fn ask() -> Answer {
    Answer {
        done: true,
        ..Default::default()
    }
}

/// Light or dark, from the background's luminance.
fn scheme_of([r, g, b]: Rgb) -> ColorScheme {
    let y = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
    if y > 127.0 {
        ColorScheme::Light
    } else {
        ColorScheme::Dark
    }
}

/// Light or dark, from `COLORFGBG` (`fg;bg` in the 16 colours: rxvt, Konsole).
fn scheme_of_env(v: &str) -> Option<ColorScheme> {
    let bg: u8 = v.rsplit(';').next()?.parse().ok()?;
    match bg {
        7 | 9..=15 => Some(ColorScheme::Light),
        0..=8 => Some(ColorScheme::Dark),
        _ => None,
    }
}

/// What [`detect`] found.
pub struct Detected {
    /// Ctrl+C was typed while the terminal was asked.
    pub interrupted: bool,
    /// Takes an answer that is still to come out of the input.
    pub late: Late,
}

/// Fill in `caps` for this terminal; `monochrome`: no colours are wanted (`NO_COLOR`).
pub fn detect(caps: &mut TerminalCapabilities, monochrome: bool) -> Detected {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    caps.colors = if monochrome {
        ColorDepth::Monochrome
    } else {
        depth(var)
    };
    caps.hyperlinks = !matches!(var("TERM").as_deref(), Some("linux" | "dumb"));
    // Neither the Linux console nor a dumb terminal knows the question, and without colours the
    // answer changes nothing.
    let a = if caps.colors == ColorDepth::Monochrome || !caps.hyperlinks {
        Answer {
            done: true,
            ..Default::default()
        }
    } else {
        ask()
    };
    caps.background_color = a.bg;
    caps.foreground_color = a.fg;
    if let Some(s) =
        a.bg.map(scheme_of)
            .or_else(|| scheme_of_env(&var("COLORFGBG")?))
    {
        caps.background = s;
    }
    Detected {
        interrupted: a.interrupted,
        late: Late::new(a.done, Instant::now()),
    }
}

/// Takes an OSC answer that comes after [`PATIENCE`] out of the key events the event reader
/// makes of it: Alt+`]`, its characters, then Alt+`\` or Ctrl+G.
pub struct Late {
    /// Until when an answer may still come (`None`: it has come, or none is expected).
    until: Option<Instant>,
    /// The answer being taken out: when it began, and its events so far.
    inside: Option<(Instant, usize)>,
}

impl Late {
    fn new(answered: bool, now: Instant) -> Self {
        Self {
            until: (!answered).then(|| now + Duration::from_secs(10)),
            inside: None,
        }
    }

    /// Whether `ev` is part of a late answer, and no key of the user's.
    pub fn takes(&mut self, ev: &Event, now: Instant) -> bool {
        let Some(until) = self.until else {
            return false;
        };
        let Event::Key(k) = ev else { return false };
        if k.kind != KeyEventKind::Press {
            return false;
        }
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        match self.inside {
            // An answer is short and comes at once: a key typed much later is the user's.
            Some((since, n)) if n < 40 && now.duration_since(since) < Duration::from_secs(1) => {
                let end = match k.code {
                    KeyCode::Char('\\') => alt,
                    KeyCode::Char('g') => k.modifiers.contains(KeyModifiers::CONTROL),
                    _ => false,
                };
                self.inside = (!end).then_some((since, n + 1));
                true
            }
            _ if alt && k.code == KeyCode::Char(']') && now < until => {
                self.inside = Some((now, 0));
                true
            }
            _ => {
                self.inside = None;
                if now >= until {
                    self.until = None;
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    #[cfg(not(windows))]
    fn env<'a>(vars: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| vars.iter().find(|v| v.0 == k).map(|v| v.1.to_owned())
    }

    #[test]
    #[cfg(not(windows))]
    fn the_depth_follows_the_environment() {
        use ColorDepth::*;
        for (vars, want) in [
            (&[("TERM", "xterm-256color")][..], Ansi256),
            (
                &[("TERM", "xterm-256color"), ("COLORTERM", "truecolor")],
                TrueColor,
            ),
            (&[("TERM", "tmux-256color")], Ansi256),
            (
                &[
                    ("TERM", "screen-256color"),
                    ("COLORTERM", "truecolor"),
                    ("TMUX", "/tmp/x"),
                ],
                TrueColor,
            ),
            // GNU screen: no 24-bit colour, whatever the terminal around it shows.
            (
                &[("TERM", "screen-256color"), ("COLORTERM", "truecolor")],
                Ansi256,
            ),
            (&[("TERM", "xterm-kitty")], TrueColor),
            (&[("TERM", "linux")], Ansi16),
            (&[("TERM", "xterm")], Ansi16),
            (&[("TERM", "dumb"), ("COLORTERM", "truecolor")], Monochrome),
            (&[], Ansi16),
        ] {
            assert_eq!(depth(env(vars)), want, "{vars:?}");
        }
    }

    #[test]
    fn a_terminals_answers_are_read() {
        let a =
            answers(b"\x1b]10;rgb:cdcd/d6d6/f4f4\x1b\\\x1b]11;rgb:1e1e/1e1e/2e2e\x07\x1b[?62;4c");
        assert_eq!(a.fg, Some([0xcd, 0xd6, 0xf4]));
        assert_eq!(a.bg, Some([0x1e, 0x1e, 0x2e]));
        assert!(a.done && !a.interrupted);
        // Half an answer is none; one without the colours is still an answer.
        assert_eq!(answers(b"\x1b]11;rgb:1e1e/1e1e/2e"), Answer::default());
        assert!(answers(b"\x1b[?1;2c").done);
        // A focus or mouse report in between is no answer.
        assert!(!answers(b"\x1b[I\x1b[<35;10;3Mc").done);
        assert!(answers(b"\x03").interrupted);
        assert_eq!(rgb("rgb:f/8/0"), Some([255, 136, 0]));
        assert_eq!(rgb("rgba:ffff/ffff/ffff/8000"), Some([255; 3]));
        assert_eq!(rgb("rgb:zz/0/0"), None);
    }

    #[test]
    fn the_scheme_follows_the_background() {
        assert_eq!(scheme_of([0xff, 0xff, 0xff]), ColorScheme::Light);
        assert_eq!(scheme_of([0x1e, 0x1e, 0x2e]), ColorScheme::Dark);
        assert_eq!(scheme_of_env("0;15"), Some(ColorScheme::Light));
        assert_eq!(scheme_of_env("15;default;0"), Some(ColorScheme::Dark));
        assert_eq!(scheme_of_env("15;default"), None);
    }

    /// An answer that comes after the wait is no typing; the keys around it are.
    #[test]
    fn a_late_answer_is_not_typed() {
        let now = Instant::now();
        let key = |c, m| Event::Key(KeyEvent::new(KeyCode::Char(c), m));
        let mut late = Late::new(false, now);
        assert!(!late.takes(&key('j', KeyModifiers::NONE), now));
        assert!(late.takes(&key(']', KeyModifiers::ALT), now));
        for c in "11;rgb:1e1e/1e1e/2e2e".chars() {
            assert!(late.takes(&key(c, KeyModifiers::NONE), now), "{c}");
        }
        assert!(late.takes(&key('\\', KeyModifiers::ALT), now));
        assert!(!late.takes(&key('j', KeyModifiers::NONE), now));
        // Cut short: what is typed a second later is typed.
        assert!(late.takes(&key(']', KeyModifiers::ALT), now));
        let later = now + Duration::from_secs(2);
        assert!(!late.takes(&key('j', KeyModifiers::NONE), later));
        // Answered in time: Alt+] is a key like any other.
        assert!(!Late::new(true, now).takes(&key(']', KeyModifiers::ALT), now));
    }
}
