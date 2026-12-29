//! Output plumbing for every command: `-o/--output text|json`.
//!
//! A command returns a typed result implementing [`CommandOutput`] (`Serialize + JsonSchema`
//! plus a text renderer) and hands it to [`Output::finish`]:
//! - `text`: the renderer's output on stdout;
//! - `json`: exactly one JSON document on stdout.
//!
//! stdout carries data only; logs and progress go to stderr. Errors are printed by
//! [`Output::error`]: JSON on stdout in json mode, `error:` + `hint:` on stderr otherwise.
//!
//! Nothing here (or anywhere a run, a prove, cleanup or a signal handler can reach) prints
//! with `eprintln!`: that macro panics when stderr is gone (the terminal or SSH session closed,
//! `2>&1 | head`), and a panic skips cleanup. Every line for stderr goes through
//! [`stderr_line`] / `stderr_text`, which never fail; the first write a closed stderr
//! refuses runs the hooks of [`on_stderr_closed`] (the CLI cancels its command there, as a
//! signal would), and later lines are dropped.
//! In-process consumers (the app) read the command's events from [`Output::bus`].
//!
//! Every JSON result is wrapped in the common envelope ([`Envelope`]): the result's own fields
//! plus `next` ([`NextStep`]s, each with its CLI command) and `warnings` (the result's own plus
//! every `Output::warn` of the command).

use std::io::Write;

use schemars::JsonSchema;
use serde::Serialize;

use crate::errors::ErrorBody;
use crate::events::{EventBus, LogLevel};
use crate::report::style::{bold, dim, red, yellow};

/// `-o/--output`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
}

impl OutputFormat {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "text" => Some(Self::Text),
            "json" => Some(Self::Json),
            _ => None,
        }
    }

    /// Machine formats print JSON (also for errors).
    pub fn is_machine(self) -> bool {
        self == Self::Json
    }
}

/// A suggested next step: what it does and the CLI command.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize, JsonSchema)]
pub struct NextStep {
    /// What the step does, in a few words.
    pub title: String,
    /// The command line (`oprobe …`), quoted for a POSIX shell.
    pub cli: String,
    /// The same command as arguments, to run without a shell.
    pub argv: Vec<String>,
}

impl NextStep {
    pub(crate) fn new(title: impl Into<String>, cli: impl Into<String>) -> Self {
        let cli = cli.into();
        Self {
            title: title.into(),
            argv: shell_words(&cli),
            cli,
        }
    }
}

/// Split a POSIX shell command line as `crate::model::spec::shell_quote` quotes it: single
/// quotes, double quotes and backslashes; no expansion.
pub(crate) fn shell_words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                started = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    cur.push(c);
                }
            }
            '"' => {
                started = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => {
                            if let Some(n) = chars.next() {
                                cur.push(n);
                            }
                        }
                        c => cur.push(c),
                    }
                }
            }
            '\\' => {
                started = true;
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                started = true;
                cur.push(c);
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// The common envelope of every JSON command result: the result's fields, then `next` and
/// `warnings`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Envelope<T> {
    #[serde(flatten)]
    pub result: T,
    /// Suggested next steps.
    pub next: Vec<NextStep>,
    /// Warnings of the command (also printed on stderr in text mode).
    pub warnings: Vec<String>,
}

impl<'a, T: CommandOutput> Envelope<&'a T> {
    /// `v` with its own next steps and warnings, plus `extra_warnings`.
    pub(crate) fn of(v: &'a T, extra_warnings: Vec<String>) -> Self {
        let mut warnings = v.warnings();
        for w in extra_warnings {
            if !warnings.contains(&w) {
                warnings.push(w);
            }
        }
        Self {
            next: v.next(),
            warnings,
            result: v,
        }
    }
}

/// The JSON of `v` in its envelope (what `-o json` prints).
#[cfg(test)]
pub(crate) fn envelope_value<T: CommandOutput>(
    v: &T,
    extra_warnings: Vec<String>,
) -> serde_json::Value {
    if !v.enveloped() {
        return serde_json::to_value(v).unwrap_or_default();
    }
    serde_json::to_value(Envelope::of(v, extra_warnings)).unwrap_or_default()
}

/// The typed result of a command.
pub trait CommandOutput: Serialize + JsonSchema {
    /// Human text (may contain ANSI colors when enabled).
    fn text(&self) -> String;

    /// Exit code of the command for this result (0 unless a gate failed).
    fn exit_code(&self) -> u8 {
        0
    }

    /// Suggested next steps (`next` in the JSON envelope).
    fn next(&self) -> Vec<NextStep> {
        Vec::new()
    }

    /// Warnings that belong to the result (`warnings` in the JSON envelope; the command's
    /// `Output::warn` lines are added).
    fn warnings(&self) -> Vec<String> {
        Vec::new()
    }

    /// Whether the JSON form is wrapped in the [`Envelope`] (false only for documents printed
    /// verbatim, such as a JSON Schema).
    fn enveloped(&self) -> bool {
        true
    }
}

/// Per-command output context.
#[derive(Clone, Debug)]
pub struct Output {
    pub format: OutputFormat,
    pub quiet: bool,
    /// No prompts, no live terminal redraws (implied when stdin/stdout is not a TTY).
    pub non_interactive: bool,
    bus: EventBus,
    /// Every `warn` of the command (the JSON envelope's `warnings`).
    warned: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl Output {
    /// Set up output for `format`.
    pub fn new(format: OutputFormat, quiet: bool, non_interactive: bool) -> Self {
        let bus = EventBus::new();
        if format != OutputFormat::Text {
            // Machine formats never carry ANSI colors.
            crate::report::style::set(false);
        }
        Self {
            format,
            quiet,
            non_interactive,
            bus,
            warned: Default::default(),
        }
    }

    /// An output that writes nothing to stdout (tests, in-process use).
    pub fn silent() -> Self {
        Self {
            format: OutputFormat::Json,
            quiet: true,
            non_interactive: true,
            bus: EventBus::new(),
            warned: Default::default(),
        }
    }

    /// The event bus of this command (in-process consumers subscribe to it).
    pub fn bus(&self) -> &EventBus {
        &self.bus
    }

    /// A progress/log line on stderr (and a `log` event); nothing on stderr with `-q`. Like
    /// every line this writes, it never carries a URL's credentials (a message may quote a
    /// storage error, and storage errors quote URLs).
    pub fn info(&self, msg: impl Into<String>) {
        let msg = crate::util::strip_url_credentials(&msg.into());
        if !self.quiet {
            stderr_line(&msg);
        }
        self.bus.log(LogLevel::Info, msg);
    }

    /// A warning: stderr (even with `-q`) and a `log` event.
    pub fn warn(&self, msg: impl Into<String>) {
        let msg = crate::util::strip_url_credentials(&msg.into());
        if let Ok(mut w) = self.warned.lock() {
            w.push(crate::report::style::strip_ansi(&msg));
        }
        stderr_line(format_args!("{} {msg}", yellow("warning:")));
        self.bus.log(LogLevel::Warn, msg);
    }

    /// The warnings given so far.
    pub(crate) fn warnings(&self) -> Vec<String> {
        self.warned.lock().map(|w| w.clone()).unwrap_or_default()
    }

    /// Print a command's result and return its exit code.
    pub fn finish<T: CommandOutput>(&self, v: &T) -> anyhow::Result<u8> {
        // The progress before the result, as a terminal showing both expects.
        flush_stderr(std::time::Duration::from_secs(1));
        let mut out = std::io::stdout().lock();
        match self.format {
            OutputFormat::Text => {
                let t = v.text();
                out.write_all(t.as_bytes())?;
                if !t.is_empty() && !t.ends_with('\n') {
                    out.write_all(b"\n")?;
                }
            }
            OutputFormat::Json => {
                if v.enveloped() {
                    serde_json::to_writer_pretty(&mut out, &Envelope::of(v, self.warnings()))?;
                } else {
                    serde_json::to_writer_pretty(&mut out, v)?;
                }
                out.write_all(b"\n")?;
            }
        }
        let _ = std::io::stdout().flush();
        Ok(v.exit_code())
    }

    /// Print a classified error (JSON on stdout in json mode) and return its exit code.
    pub fn error(&self, e: &ErrorBody) -> u8 {
        match self.format {
            OutputFormat::Json => {
                let v = serde_json::json!({"type": "error", "error": e});
                flush_stderr(std::time::Duration::from_secs(1));
                let mut out = std::io::stdout().lock();
                // A closed stdout (`| head`) is not worth a second error.
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&v).unwrap_or_default()
                );
                let _ = out.flush();
            }
            OutputFormat::Text => {
                stderr_line(format_args!("{} {}", red(&bold("error:")), e.message));
                if let Some(h) = &e.hint {
                    stderr_line(format_args!("{} {h}", yellow(&bold("hint:"))));
                }
                stderr_line(dim(&format!("({})", e.code)));
            }
        }
        e.exit_code()
    }
}

/// What became of the process's stderr: whether a write to it was refused, and who to tell.
#[derive(Default)]
struct ErrStream {
    closed: std::sync::atomic::AtomicBool,
    hooks: std::sync::Mutex<Vec<Box<dyn Fn() + Send + Sync>>>,
}

impl ErrStream {
    /// Write `text` to `w` (stderr) and flush it. A refused write closes the stream: the
    /// hooks run, once, and nothing is written from then on. A stream that is only full for
    /// now (`WouldBlock`: a non-blocking pipe) loses the text and stays open.
    fn write(&self, w: &mut dyn Write, text: &str) {
        use std::sync::atomic::Ordering;
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let Err(e) = w.write_all(text.as_bytes()).and_then(|()| w.flush()) else {
            return;
        };
        if e.kind() == std::io::ErrorKind::WouldBlock || self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        // Taken out first: a hook runs without the lock.
        let hooks = std::mem::take(&mut *self.hooks.lock().unwrap_or_else(|e| e.into_inner()));
        for hook in hooks {
            hook();
        }
    }

    /// Run `hook` when the stream closes (at once when it already has).
    fn on_closed(&self, hook: Box<dyn Fn() + Send + Sync>) {
        let mut hooks = self.hooks.lock().unwrap_or_else(|e| e.into_inner());
        // Read under the lock: a stream closing now either takes the hook or is seen here.
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            drop(hooks);
            hook();
        } else {
            hooks.push(hook);
        }
    }
}

static STDERR: std::sync::LazyLock<ErrStream> = std::sync::LazyLock::new(ErrStream::default);

/// What the stderr writer thread is handed.
enum ErrMsg {
    Text(String),
    /// Answer once everything before it is written.
    Flush(std::sync::mpsc::SyncSender<()>),
}

/// Texts for stderr waiting for the writer thread, at most.
const STDERR_QUEUE: usize = 1024;

/// Kept texts ([`stderr_line_kept`]) that found the queue full, at most.
const STDERR_KEPT: usize = 64;

/// Kept texts that found the queue full: written once the queue has drained, before a flush
/// answers. 9.3.4 dropped them like any text, so under backpressure (a slow terminal, a pipe
/// read late) a command's final error could be lost behind its progress lines.
static STDERR_OVERFLOW: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Write what [`STDERR_OVERFLOW`] holds.
fn write_overflow() {
    let kept = std::mem::take(&mut *STDERR_OVERFLOW.lock().unwrap_or_else(|e| e.into_inner()));
    for text in kept {
        STDERR.write(&mut std::io::stderr().lock(), &text);
    }
}

/// The writer thread's next message: the queued ones in order, and the kept overflow once the
/// queue is empty. `None` once every sender is gone.
fn next_message(rx: &std::sync::mpsc::Receiver<ErrMsg>) -> Option<ErrMsg> {
    match rx.try_recv() {
        Ok(m) => Some(m),
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            write_overflow();
            rx.recv().ok()
        }
        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
            write_overflow();
            None
        }
    }
}

/// The one thread that writes to stderr, and its queue (`None`: it could not start; texts
/// are then written where they are produced).
///
/// A stderr that is open but not read (a terminal paused with Ctrl-S, a pipe nobody drains)
/// blocks the write that fills it, and every later one waits for its lock. 9.3.2 wrote where
/// the text was produced: the signal handler's "stopping…" waited behind the live line, so
/// the second Ctrl-C, SIGTERM or SIGHUP was never seen and nothing could stop the process,
/// and a cancelled run's cleanup waited too. Now only this thread waits on stderr; whoever
/// produces a text queues it, and a full queue drops it (nobody is reading).
static STDERR_QUEUE_TX: std::sync::LazyLock<Option<std::sync::mpsc::SyncSender<ErrMsg>>> =
    std::sync::LazyLock::new(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<ErrMsg>(STDERR_QUEUE);
        std::thread::Builder::new()
            .name("oprobe-stderr".into())
            .spawn(move || {
                while let Some(msg) = next_message(&rx) {
                    match msg {
                        ErrMsg::Text(text) => STDERR.write(&mut std::io::stderr().lock(), &text),
                        ErrMsg::Flush(done) => {
                            write_overflow();
                            let _ = done.try_send(());
                        }
                    }
                }
            })
            .ok()
            .map(|_| tx)
    });

/// Write `text` to stderr as it is (no newline added: a live line redraws itself). Never
/// panics, never fails and never blocks: see the module documentation and
/// [`STDERR_QUEUE_TX`].
pub(crate) fn stderr_text(text: &str) {
    match &*STDERR_QUEUE_TX {
        Some(tx) => {
            let _ = tx.try_send(ErrMsg::Text(text.to_owned()));
        }
        None => STDERR.write(&mut std::io::stderr().lock(), text),
    }
}

/// Wait until every text queued for stderr so far is written, for at most `timeout`;
/// whether it was. Called before stdout is written (a terminal shows both in order) and
/// before the process exits.
pub fn flush_stderr(timeout: std::time::Duration) -> bool {
    let Some(tx) = &*STDERR_QUEUE_TX else {
        return true;
    };
    let deadline = std::time::Instant::now() + timeout;
    let (done, written) = std::sync::mpsc::sync_channel(1);
    let mut msg = ErrMsg::Flush(done);
    loop {
        match tx.try_send(msg) {
            Ok(()) => break,
            Err(std::sync::mpsc::TrySendError::Full(back)) => {
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                msg = back;
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return true,
        }
    }
    written
        .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
        .is_ok()
}

static STDERR_MUTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// While the app fills the terminal, progress and warning lines on stderr would be drawn over
/// it (18.1 did); they still reach the event bus.
pub fn mute_stderr(on: bool) {
    STDERR_MUTED.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Write one line to stderr. Never panics and never fails: see the module documentation.
pub fn stderr_line(line: impl std::fmt::Display) {
    if STDERR_MUTED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    stderr_text(&format!("{line}\n"));
}

/// [`stderr_line`] for a line that must not be dropped when the queue is full (a command's
/// error and its hint): it waits beside the queue and is written once the queue drains, or at
/// the next [`flush_stderr`]. Still never blocks.
pub fn stderr_line_kept(line: impl std::fmt::Display) {
    let text = format!("{line}\n");
    match &*STDERR_QUEUE_TX {
        Some(tx) => send_kept(tx, text),
        None => STDERR.write(&mut std::io::stderr().lock(), &text),
    }
}

/// Queue `text`, or keep it in [`STDERR_OVERFLOW`] when the queue is full.
fn send_kept(tx: &std::sync::mpsc::SyncSender<ErrMsg>, text: String) {
    if let Err(std::sync::mpsc::TrySendError::Full(ErrMsg::Text(text))) =
        tx.try_send(ErrMsg::Text(text))
    {
        let mut kept = STDERR_OVERFLOW.lock().unwrap_or_else(|e| e.into_inner());
        if kept.len() < STDERR_KEPT {
            kept.push(text);
        }
    }
}

/// Run `hook` once when a write to stderr is refused because its reader is gone (at once when
/// that has already happened). A command that measures stops there as it does on a signal:
/// nobody is left to read its progress, and it must still clean up.
pub fn on_stderr_closed(hook: impl Fn() + Send + Sync + 'static) {
    STDERR.on_closed(Box::new(hook));
}

/// Exit code of a command whose reader closed stdout (`oprobe runs list | head`): 128 + SIGPIPE,
/// as shells report a CLI stopped by a broken pipe.
pub const EXIT_BROKEN_PIPE: u8 = 141;

/// Whether `e` is a write to a closed pipe.
pub fn is_broken_pipe(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe)
            || c.downcast_ref::<serde_json::Error>()
                .and_then(|j| j.io_error_kind())
                .is_some_and(|k| k == std::io::ErrorKind::BrokenPipe)
    })
}

/// Exit quietly (no panic message) when a `print!` hits a closed stdout.
pub fn quiet_broken_pipes() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or_default();
        if msg.starts_with("failed printing to stdout") && msg.contains("Broken pipe") {
            std::process::exit(EXIT_BROKEN_PIPE.into());
        }
        default(info);
    }));
}

/// Whether stdin and stdout are both terminals.
pub fn interactive_terminal() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `next` as argv (10.0 P2.5): the words a shell would pass, quotes removed.
    #[test]
    fn a_next_step_carries_its_argv() {
        let n = NextStep::new(
            "x",
            "oprobe run 'r2://b/x?account_id=A B' --set \"label=a b\" --set k=v\\ w",
        );
        assert_eq!(
            n.argv,
            [
                "oprobe",
                "run",
                "r2://b/x?account_id=A B",
                "--set",
                "label=a b",
                "--set",
                "k=v w"
            ]
        );
        assert_eq!(shell_words("  a  ''  b "), ["a", "", "b"]);
    }

    /// A warning that quotes a storage error never prints or keeps (the JSON envelope's
    /// `warnings`, the `log` events) the signature of the URL in it.
    #[test]
    fn warnings_never_carry_a_urls_credentials() {
        let out = Output::silent();
        let events = out.bus().channel();
        out.warn("cleanup failed: GET https://b.example/k?X-Amz-Expires=60&X-Amz-Signature=SECRET");
        let kept = out.warnings();
        assert_eq!(
            kept,
            ["cleanup failed: GET https://b.example/k?X-Amz-Expires=60"]
        );
        let logged = format!("{:?}", events.try_recv());
        assert!(logged.contains("X-Amz-Expires=60"), "{logged}");
        assert!(!logged.contains("SECRET"), "{logged}");
    }

    /// A stderr whose reader is gone (a closed terminal, `2>&1 | head`) refuses the write:
    /// 9.2 printed with `eprintln!`, which panics there, and the panic skipped cleanup. The
    /// refused write is no error to the caller; it runs the hooks once, and later lines are
    /// dropped.
    /// A kept line (a command's final error) that finds the queue full waits beside it and is
    /// written once the queue has drained. 9.3.4 dropped it like a progress line.
    #[test]
    fn a_kept_line_survives_a_full_queue() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<ErrMsg>(1);
        tx.try_send(ErrMsg::Text(String::new())).unwrap();
        assert!(tx.try_send(ErrMsg::Text("dropped".into())).is_err(), "full");
        send_kept(&tx, String::new());
        assert_eq!(
            STDERR_OVERFLOW.lock().unwrap().len(),
            1,
            "kept beside the queue"
        );
        // The queued text first, then (the queue empty) the kept one is written.
        assert!(matches!(next_message(&rx), Some(ErrMsg::Text(_))));
        drop(tx);
        assert!(next_message(&rx).is_none());
        assert!(STDERR_OVERFLOW.lock().unwrap().is_empty(), "written");
    }

    #[test]
    fn a_closed_stderr_runs_its_hooks_once_and_never_fails() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        /// Accepts `open` writes, then fails every one as `kind`.
        struct Pipe {
            open: usize,
            kind: std::io::ErrorKind,
            written: String,
            attempts: usize,
        }
        impl Write for Pipe {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.attempts += 1;
                if self.open == 0 {
                    return Err(self.kind.into());
                }
                self.open -= 1;
                self.written.push_str(&String::from_utf8_lossy(buf));
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let pipe = |open, kind| Pipe {
            open,
            kind,
            written: String::new(),
            attempts: 0,
        };
        let counter = |stream: &ErrStream| {
            let fired = Arc::new(AtomicUsize::new(0));
            let f = fired.clone();
            stream.on_closed(Box::new(move || {
                f.fetch_add(1, Ordering::SeqCst);
            }));
            fired
        };

        let stream = ErrStream::default();
        let fired = counter(&stream);
        let mut w = pipe(1, std::io::ErrorKind::BrokenPipe);
        stream.write(&mut w, "uploading\n");
        assert_eq!(fired.load(Ordering::SeqCst), 0);
        stream.write(&mut w, "cleaning up\n");
        assert_eq!(fired.load(Ordering::SeqCst), 1, "the refused write");
        stream.write(&mut w, "more\n");
        stream.write(&mut w, "and more\n");
        assert_eq!(fired.load(Ordering::SeqCst), 1, "once");
        assert_eq!(w.written, "uploading\n");
        assert_eq!(w.attempts, 2, "a closed stream is not written to again");
        // A hook registered after the stream closed runs at once.
        assert_eq!(counter(&stream).load(Ordering::SeqCst), 1);

        // A terminal that hung up answers `EIO`, not `EPIPE`: closed all the same.
        let stream = ErrStream::default();
        let fired = counter(&stream);
        stream.write(&mut pipe(0, std::io::ErrorKind::Other), "x\n");
        assert_eq!(fired.load(Ordering::SeqCst), 1);
        // A pipe that is only full loses the line and stays open.
        let stream = ErrStream::default();
        let fired = counter(&stream);
        stream.write(&mut pipe(0, std::io::ErrorKind::WouldBlock), "x\n");
        assert_eq!(fired.load(Ordering::SeqCst), 0);
        let mut w = pipe(1, std::io::ErrorKind::BrokenPipe);
        stream.write(&mut w, "y\n");
        assert_eq!(w.written, "y\n");
    }

    #[test]
    fn formats_parse() {
        for (s, f) in [("text", OutputFormat::Text), ("JSON", OutputFormat::Json)] {
            assert_eq!(OutputFormat::parse(s), Some(f));
        }
        assert!(OutputFormat::parse("xml").is_none());
        assert!(OutputFormat::parse("html").is_none());
        assert!(OutputFormat::Json.is_machine());
    }

    #[test]
    fn the_envelope_adds_next_and_warnings() {
        #[derive(Serialize, JsonSchema)]
        struct R {
            n_count: u64,
        }
        impl CommandOutput for R {
            fn text(&self) -> String {
                String::new()
            }
            fn next(&self) -> Vec<NextStep> {
                vec![NextStep::new("show it", "oprobe show last")]
            }
            fn warnings(&self) -> Vec<String> {
                vec!["own".into()]
            }
        }
        let v = envelope_value(&R { n_count: 3 }, vec!["own".into(), "warned".into()]);
        assert_eq!(v["n_count"], 3);
        assert_eq!(v["next"][0]["cli"], "oprobe show last");
        assert_eq!(v["warnings"], serde_json::json!(["own", "warned"]));
        let o = Output::silent();
        o.warn("careful");
        assert_eq!(o.warnings(), vec!["careful".to_owned()]);
    }

    #[test]
    fn broken_pipes_are_recognized() {
        let e: anyhow::Error = std::io::Error::from(std::io::ErrorKind::BrokenPipe).into();
        assert!(is_broken_pipe(&e.context("writing the result")));
        let e: anyhow::Error = std::io::Error::from(std::io::ErrorKind::NotFound).into();
        assert!(!is_broken_pipe(&e));
    }
}
