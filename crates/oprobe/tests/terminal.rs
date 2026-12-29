//! The app in a real terminal (a pseudo-terminal): what closing it does.
#![cfg(target_os = "linux")]

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn pty() -> (OwnedFd, OwnedFd) {
    let (mut master, mut slave) = (0, 0);
    let size = libc::winsize {
        ws_row: 40,
        ws_col: 120,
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

/// 18.2: the terminal's window closes: the app ends by itself. 18.1 never did: it read the
/// terminal that was gone at 100 % of a CPU, and SIGTERM did not stop it.
#[test]
fn closing_the_terminal_ends_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let (master, slave) = pty();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oprobe"));
    cmd.env("OPROBE_DATA_DIR", dir.path())
        .env("OPROBE_CONFIG", dir.path().join("config.toml"))
        .env("TERM", "xterm-256color")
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
    let mut child = cmd.spawn().unwrap();
    // The command holds the terminal's other end open until it goes.
    drop(cmd);
    // Up once it has drawn its first screen: something came, then nothing for a second.
    let mut screen = std::fs::File::from(master);
    let mut buf = [0u8; 65536];
    let mut drawn = Vec::new();
    let started = Instant::now();
    loop {
        let mut p = libc::pollfd {
            fd: screen.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one live descriptor.
        let ready = unsafe { libc::poll(&mut p, 1, 1000) } > 0;
        if ready {
            let n = std::io::Read::read(&mut screen, &mut buf).unwrap();
            drawn.extend_from_slice(&buf[..n]);
        } else if drawn.windows(5).any(|w| w == b"1049h") {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "never drew");
    }
    assert!(child.try_wait().unwrap().is_none(), "the app is up");
    drop(screen);
    let since = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if since.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("still running 15 s after its terminal closed");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.signal(), None, "it left by itself: {status}");
}
