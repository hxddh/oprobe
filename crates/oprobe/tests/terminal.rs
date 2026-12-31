//! The app in a real terminal (a pseudo-terminal): the colours it takes from it, and what
//! closing it does.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

fn pty(cols: u16, rows: u16) -> (OwnedFd, OwnedFd) {
    let (mut master, mut slave) = (0, 0);
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: both pointers are to live integers, and the size outlives the call.
    let r = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &size,
        )
    };
    assert_eq!(r, 0, "{}", std::io::Error::last_os_error());
    // The app must not hold its own terminal's far end open.
    // SAFETY: `master` is the descriptor just made.
    unsafe { libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC) };
    // SAFETY: `openpty` made both, and nothing else owns them.
    unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) }
}

/// The app in a terminal of its own, up once it has drawn its first screen.
struct InTerminal {
    child: Child,
    screen: std::fs::File,
    drawn: Vec<u8>,
    _dir: tempfile::TempDir,
}

/// What a terminal answers when it is asked for its colours.
const DARK: &[u8] = b"\x1b]10;rgb:cdcd/d6d6/f4f4\x1b\\\x1b]11;rgb:1e1e/1e1e/2e2e\x1b\\\x1b[?62;4c";
const LIGHT: &[u8] = b"\x1b]10;rgb:0000/0000/0000\x07\x1b]11;rgb:ffff/ffff/ffff\x07\x1b[?62;4c";

impl InTerminal {
    /// Start it; the terminal sends `answer` when asked for its colours (`None`: nothing).
    fn start(answer: Option<&[u8]>) -> Self {
        Self::start_in(tempfile::tempdir().unwrap(), (120, 40), &[], answer)
    }

    /// Start it with `args` on the data in `dir`, in a terminal of `cols` by `rows`.
    fn start_in(
        dir: tempfile::TempDir,
        (cols, rows): (u16, u16),
        args: &[&str],
        answer: Option<&[u8]>,
    ) -> Self {
        let (master, slave) = pty(cols, rows);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oprobe"));
        cmd.args(args)
            .env("LANG", "en_US.UTF-8")
            .env("OPROBE_DATA_DIR", dir.path())
            .env("OPROBE_CONFIG", dir.path().join("config.toml"))
            .env("XDG_DATA_HOME", dir.path().join("xdg"))
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env_remove("NO_COLOR")
            .env_remove("COLORFGBG")
            .env_remove("TMUX")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().unwrap();
        // The command holds the terminal's other end open until it goes.
        drop(cmd);
        let mut app = Self {
            child,
            screen: std::fs::File::from(master),
            drawn: Vec::new(),
            _dir: dir,
        };
        // Up once something came, then nothing for a second.
        let mut answered = false;
        let started = Instant::now();
        loop {
            let ready = app.read();
            if !answered && app.drew(b"\x1b]11;?") {
                answered = true;
                if let Some(a) = answer {
                    app.screen.write_all(a).unwrap();
                }
            }
            if !ready && app.drew(b"1049h") && app.drawn.len() > 800 {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(30), "never drew");
        }
        assert!(answered, "it asks for the colours");
        assert!(app.child.try_wait().unwrap().is_none(), "the app is up");
        app
    }

    /// Read what it draws, waiting a second for it; whether something came.
    fn read(&mut self) -> bool {
        let mut p = libc::pollfd {
            fd: self.screen.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one live descriptor.
        let ready = unsafe { libc::poll(&mut p, 1, 1000) } > 0;
        if ready {
            let mut buf = [0u8; 65536];
            // The far end is gone once the app is.
            let n = self.screen.read(&mut buf).unwrap_or(0);
            self.drawn.extend_from_slice(&buf[..n]);
            return n > 0;
        }
        false
    }

    fn drew(&self, what: &[u8]) -> bool {
        self.drawn.windows(what.len()).any(|w| w == what)
    }

    /// The text it drew, without its escape sequences.
    fn text(&self) -> String {
        let drawn = String::from_utf8_lossy(&self.drawn);
        let mut out = String::new();
        let mut rest = drawn.chars();
        while let Some(c) = rest.next() {
            if c != '\u{1b}' {
                out.push(c);
            } else if rest.next() == Some('[') {
                // A control sequence ends at its first letter; one that moves the cursor parts
                // the text.
                let end = rest.by_ref().find(|c| ('@'..='~').contains(c));
                if end != Some('m') {
                    out.push('\n');
                }
            }
        }
        out
    }

    /// How it ended, by itself and soon.
    fn ends(&mut self) -> ExitStatus {
        let since = Instant::now();
        loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                return s;
            }
            assert!(
                since.elapsed() < Duration::from_secs(15),
                "still running after 15 s"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for InTerminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 18.2: the terminal's window closes: the app ends by itself. 18.1 never did: it read the
/// terminal that was gone at 100 % of a CPU, and SIGTERM did not stop it.
#[test]
fn closing_the_terminal_ends_the_app() {
    let mut app = InTerminal::start(Some(DARK));
    app.screen = std::fs::File::open("/dev/null").unwrap();
    let status = app.ends();
    assert_eq!(status.signal(), None, "it left by itself: {status}");
}

/// 18.3: the app draws for the terminal's own background, which it asks for: its accent is the
/// light theme's on a light one and the dark theme's on a dark one. 18.2 took every terminal
/// for a dark one.
#[test]
fn the_colours_follow_the_terminals_background() {
    let (light, dark) = (&b"2;79;70;229"[..], &b"2;143;155;255"[..]);
    let app = InTerminal::start(Some(LIGHT));
    assert!(app.drew(light) && !app.drew(dark), "light");
    drop(app);
    let app = InTerminal::start(Some(DARK));
    assert!(app.drew(dark) && !app.drew(light), "dark");
}

/// 18.3: a terminal that answers nothing holds the app up for half a second and no more, an
/// answer that comes later is not typed into it, and Ctrl+Q quits.
#[test]
fn a_silent_terminal_starts_and_a_late_answer_is_not_typed() {
    let mut app = InTerminal::start(None);
    app.screen.write_all(DARK).unwrap();
    app.read();
    let from = app.drawn.len();
    while app.read() {}
    let after = String::from_utf8_lossy(&app.drawn[from..]).into_owned();
    assert!(!after.contains("rgb:"), "{after:?}");
    app.screen.write_all(b"\x11").unwrap();
    let until = Instant::now() + Duration::from_secs(15);
    while app.child.try_wait().unwrap().is_none() && Instant::now() < until {
        app.read();
    }
    assert!(app.ends().success());
}

/// 18.4: the profile's numbers keep their names whole and its requests table fits the page, in a
/// narrow terminal and a wide one. 18.3 wrote "Throttled re…" at 140 columns, and hid the
/// latency of each API past the right edge at 100. (Only a real terminal shows it: a terminal
/// lays rows out by its own rules.)
#[test]
fn the_profiles_names_and_table_fit_the_terminal() {
    for cols in [100, 140] {
        let dir = tempfile::tempdir().unwrap();
        let made = Command::new(env!("CARGO_BIN_EXE_oprobe"))
            .args(["run", "lab://demo", "-d", "1s", "-q"])
            .env("OPROBE_DATA_DIR", dir.path())
            .env("OPROBE_CONFIG", dir.path().join("config.toml"))
            .output()
            .unwrap();
        assert!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stderr)
        );
        let file = std::fs::read_dir(dir.path().join("runs"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "oprobe"))
            .unwrap();
        let app = InTerminal::start_in(dir, (cols, 200), &[file.to_str().unwrap()], Some(DARK));
        let text = app.text();
        for name in ["Failed ops", "Throttled reqs", "Total p50 / p99"] {
            assert!(
                text.contains(name),
                "no `{name}` at {cols} columns:\n{text}"
            );
        }
    }
}
