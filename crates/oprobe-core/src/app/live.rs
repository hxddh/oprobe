//! Single-line live progress on stderr for `oprobe run`.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::engine::Progress;
use crate::report::style::{dim, red, yellow};
use crate::trace::Phase;
use crate::util::fmt_ms;

pub(crate) struct LiveLine {
    total: Duration,
    started: Instant,
    state: Mutex<(usize, bool)>,
}

const SPIN: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

impl LiveLine {
    pub(crate) fn new(total: Duration) -> Self {
        Self {
            total,
            started: Instant::now(),
            state: Mutex::new((0, false)),
        }
    }

    fn width() -> usize {
        // Shells export COLUMNS; without it stay within a classic 80-column terminal so the
        // single status line never wraps.
        std::env::var("COLUMNS")
            .ok()
            .and_then(|c| c.trim().parse::<usize>().ok())
            .unwrap_or(80)
            .max(40)
    }

    pub(crate) fn update(&self, p: Progress) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // Through `stderr_text`: a terminal that went away stops the command, instead of being
        // drawn to for the rest of the run.
        match p {
            Progress::Message(m) => {
                crate::output::stderr_text(&format!("\r\x1b[2K{} {m}\n", dim("·")));
            }
            Progress::Snapshot(s) => {
                if st.1 {
                    return;
                }
                st.0 += 1;
                let spin = SPIN[st.0 % SPIN.len()];
                let line = match s.phase {
                    Phase::Warmup => format!(
                        "{spin} warming up… {:.1}s",
                        self.started.elapsed().as_secs_f64()
                    ),
                    Phase::Measure | Phase::Done | Phase::Verify => {
                        let frac =
                            (s.elapsed_s / self.total.as_secs_f64().max(1e-3)).clamp(0.0, 1.0);
                        let bar = crate::report::style::bar(frac, 12);
                        let sm = &s.summary;
                        let mut cols = vec![
                            format!(
                                "{spin} {} {:>5.1}/{:.0}s",
                                dim(&bar),
                                s.elapsed_s,
                                self.total.as_secs_f64()
                            ),
                            format!("{:>8.1} ops/s", sm.ops_per_s),
                            format!("{:>7.1} MiB/s", sm.mib_per_s),
                            format!("p50 {:>7}", fmt_ms(sm.latency.p50)),
                            format!("p99 {:>7}", fmt_ms(sm.latency.p99)),
                        ];
                        if sm.failed_ops > 0 {
                            cols.push(red(&format!("errors {}", sm.failed_ops)));
                        }
                        if s.resilience.throttled_responses > 0 {
                            cols.push(yellow(&format!(
                                "429/503 {}",
                                s.resilience.throttled_responses
                            )));
                        }
                        cols.push(format!("in-flight {:>3}", sm.inflight_ops));
                        fit(&cols, Self::width())
                    }
                    other => format!("{spin} {}", other.label()),
                };
                crate::output::stderr_text(&format!("\r\x1b[2K{line}"));
            }
        }
    }

    pub(crate) fn finish(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.1 = true;
        crate::output::stderr_text("\r\x1b[2K");
    }
}

/// `cols` joined by two spaces, within `width - 1` columns: a column that does not fit is
/// left out whole, never cut (11.1 U14: an 80-column terminal read `p99  30.5m`, and the cut
/// left a colour reset behind under `--color never`).
fn fit(cols: &[String], width: usize) -> String {
    let room = width.saturating_sub(1);
    let mut line = String::new();
    for c in cols {
        let sep = if line.is_empty() { "" } else { "  " };
        if crate::report::style::visible_width(&line)
            + sep.len()
            + crate::report::style::visible_width(c)
            <= room
        {
            line.push_str(sep);
            line.push_str(c);
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_column_that_does_not_fit_is_left_out_whole() {
        let cols: Vec<String> = [
            "⠹ ▊  0.1/2s",
            "500.2 ops/s",
            "31.3 MiB/s",
            "p50  23.8ms",
            "p99  30.5ms",
            "in-flight  16",
        ]
        .map(String::from)
        .to_vec();
        let line = fit(&cols, 60);
        assert_eq!(line, "⠹ ▊  0.1/2s  500.2 ops/s  31.3 MiB/s  p50  23.8ms");
        assert!(!line.contains('\x1b'));
        assert_eq!(fit(&cols, 200), cols.join("  "));
    }
}
