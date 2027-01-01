//! The full profile of `oprobe show` (`--detail` adds every section), rendered from the
//! presentation model ([`super::view`]).

use std::fmt::Write as _;

use super::Report;
use super::style::*;
use crate::analysis::diagnosis::Severity;
use crate::model::{OpRow, ReqRow, Run, VerdictLevel, WireProtocol};
use crate::trace::{ApiStats, VerbStats};
use crate::util::{fmt_bytes, fmt_ms, percent};

/// `OK` / `Review` / `Attention` / `Critical` badge of a verdict level.
pub(crate) fn verdict_badge(level: VerdictLevel) -> String {
    let color = match level {
        VerdictLevel::Ok => "42;30",
        VerdictLevel::Review => "46;30",
        VerdictLevel::Attention => "43;30",
        VerdictLevel::Critical => "41",
    };
    badge(level.label(), color)
}

fn section(out: &mut String, title: &str) {
    let _ = writeln!(out, "\n{}", bold(&cyan(title)));
}

pub(crate) fn severity_icon(s: Severity) -> String {
    match s {
        Severity::Critical => red("✖"),
        Severity::Warning => yellow("▲"),
        Severity::Info => blue("●"),
    }
}

/// Bars of stage shares: `(key, title, ratio)`, the largest highlighted.
fn share_bars(rows: &[super::view::StageShare]) -> String {
    let mut out = String::new();
    let max = rows.iter().map(|r| r.ratio).fold(0.0, f64::max).max(1e-9);
    for r in rows {
        if r.ratio < 0.0005 && r.key != "server" {
            continue;
        }
        let b = bar(r.ratio / max, 20);
        let colored = if (r.ratio - max).abs() < 1e-12 {
            magenta(&b)
        } else {
            dim(&b)
        };
        let _ = writeln!(
            out,
            "  {:<14} {colored} {:>6}",
            r.title,
            percent(r.ratio, 1)
        );
    }
    out
}

/// One request of an operation that started at `op_t_us`, with what it recorded beyond its
/// stages: the signals that explain a slow request on their own (error code, `Retry-After`,
/// the HTTP/2 stream wait and flow-control stall, the CDN cache), and with `detail` every
/// other one (round trip, retransmits, `Server-Timing`, the kernel's upload timing, region).
pub(crate) fn request_line(i: usize, r: &ReqRow, op_t_us: i64, detail: bool) -> String {
    let t = r;
    let ms = |us: u64| fmt_ms(us as f64 / 1000.0);
    let status = if r.status() == 0 {
        red("ERR")
    } else if r.status() >= 400 {
        red(&r.status().to_string())
    } else {
        green(&r.status().to_string())
    };
    let conn = match r.protocol() {
        WireProtocol::Inproc => "in-process".to_owned(),
        // The operator's own HTTP client: which connection, warm or cold, nobody observed.
        p if r.connection_unobserved() => {
            let protocol = if p == WireProtocol::H2 { "h2" } else { "h1" };
            format!(
                "{protocol} conn {}",
                super::view::ConnectionView::NOT_OBSERVED
            )
        }
        p => format!(
            "{} conn#{} {}",
            if p == WireProtocol::H2 { "h2" } else { "h1" },
            r.conn_id(),
            if r.reused() { "warm" } else { "cold" }
        ),
    };
    let mut parts = Vec::new();
    if t.queue_us() > 0 {
        parts.push(format!("queue {}", ms(t.queue_us())));
    }
    if !r.reused() && r.protocol() != WireProtocol::Inproc {
        let phases: Vec<String> = [
            ("dns", t.dns_us()),
            ("tcp", t.tcp_us()),
            ("proxy", t.proxy_us()),
            ("tls", t.tls_us()),
        ]
        .iter()
        .filter(|(_, us)| *us > 0)
        .map(|(n, us)| format!("{n} {}", ms(*us)))
        .collect();
        parts.push(format!(
            "connect {} ({})",
            ms(t.connect_us()),
            phases.join(" ")
        ));
    }
    if r.protocol() != WireProtocol::Inproc {
        parts.push(format!("send {}", ms(t.send_us())));
        parts.push(format!("ttfb {}", ms(t.ttfb_us())));
        parts.push(format!("body {}", ms(t.body_us())));
        if t.stall_us() > 0 {
            parts.push(format!("stall {}", ms(t.stall_us())));
        }
    } else {
        parts.push(format!("service {}", ms(t.ttfb_us())));
    }
    let mut s = format!(
        "    #{:<2} +{:<8} {:<24} {} {}  {}  {}",
        i + 1,
        fmt_ms((r.t_us() - op_t_us).max(0) as f64 / 1000.0),
        r.api_name(),
        status,
        dim(&conn),
        parts.join(" · "),
        dim(&format!("= {}", ms(t.total_us())))
    );
    if let Some(e) = r.error() {
        let _ = write!(s, "  {}", red(e));
    }
    let signals: Vec<String> = super::view::request_signals(r)
        .iter()
        .filter(|x| detail || x.explains())
        .map(|x| x.text())
        .collect();
    if !signals.is_empty() {
        let _ = write!(s, "  {}", yellow(&signals.join(" · ")));
    }
    if let Some(id) = r.request_id() {
        let _ = write!(s, "  {}", dim(&format!("req-id {id}")));
    }
    s
}

/// An operation with its request timeline; `detail` adds every request signal and the async
/// call stack.
pub(crate) fn slow_op_block(op: &OpRow, requests: &[&ReqRow], detail: bool) -> String {
    let mut out = String::new();
    let b = op.breakdown();
    let ms = |us: u64| fmt_ms(us as f64 / 1000.0);
    let _ = writeln!(
        out,
        "  {} {} at {:.1}s  {}",
        bold(op.verb()),
        bold(&ms(op.latency_us())),
        op.t_us() as f64 / 1e6,
        dim(&format!(
            "queue {} · backend {} · retry {} · client {}{}",
            ms(b.queue_us),
            ms(b.backend_us),
            ms(b.retry_us),
            ms(b.client_us + b.cache_us),
            if op.attempts() > 1 {
                format!(" · {} retries", op.attempts() - 1)
            } else {
                String::new()
            }
        ))
    );
    if let Some(e) = op.error() {
        let _ = writeln!(out, "    {}", red(&format!("failed: {e}")));
    }
    for (i, r) in requests.iter().take(12).enumerate() {
        let _ = writeln!(out, "{}", request_line(i, r, op.t_us(), detail));
    }
    if requests.len() > 12 {
        let _ = writeln!(
            out,
            "    {}",
            dim(&format!("… {} more requests", requests.len() - 12))
        );
    }
    if detail && let Some(t) = op.await_tree() {
        let _ = writeln!(
            out,
            "    {}",
            dim("async call stack captured while in flight:")
        );
        for l in t.lines().take(16) {
            let _ = writeln!(out, "      {}", dim(l));
        }
    }
    out
}

/// Width the default full report fits in.
pub(crate) const WIDTH: usize = 80;

/// Wrap a line to `max` visible columns at spaces (ANSI escapes are kept). Nothing is ever
/// cut: a continuation is indented two columns past the line's own indent, and a word longer
/// than the width (a URL, a command's argument) stays whole on its own line.
pub(crate) fn wrap_line(line: &str, max: usize) -> Vec<String> {
    if display_width(line) <= max {
        return vec![line.to_owned()];
    }
    let indent = line.chars().take_while(|c| *c == ' ').count();
    let cont = " ".repeat(indent + 2);
    let mut out: Vec<String> = Vec::new();
    let mut cur = " ".repeat(indent);
    let mut cur_w = indent;
    let mut fresh = true;
    for word in line[indent..].split(' ') {
        let w = display_width(word);
        if !fresh && cur_w + 1 + w > max {
            out.push(std::mem::replace(&mut cur, cont.clone()));
            cur_w = cont.len();
            fresh = true;
        }
        if !fresh {
            cur.push(' ');
            cur_w += 1;
        }
        cur.push_str(word);
        cur_w += w;
        fresh = false;
    }
    out.push(cur);
    out
}

/// Operations: compact columns by default, every column with `detail`.
pub(crate) fn verbs_table(verbs: &[VerbStats], detail: bool) -> String {
    let rows: Vec<Vec<String>> = verbs
        .iter()
        .map(|v| {
            let errors = if v.errors > 0 {
                red(&v.errors.to_string())
            } else {
                "0".into()
            };
            if detail {
                vec![
                    v.verb.clone(),
                    v.count.to_string(),
                    format!("{:.1}", v.ops_per_s),
                    format!("{:.1}", v.mib_per_s),
                    fmt_ms(v.latency.p50),
                    fmt_ms(v.latency.p90),
                    fmt_ms(v.latency.p99),
                    fmt_ms(v.latency.p999),
                    fmt_ms(v.latency.max),
                    format!("{:.2}", v.requests_per_op),
                    v.retries.to_string(),
                    percent(crate::util::ratio(v.throttled as f64, v.count as f64), 1),
                    errors,
                ]
            } else {
                vec![
                    v.verb.clone(),
                    v.count.to_string(),
                    format!("{:.1}", v.ops_per_s),
                    fmt_ms(v.latency.p50),
                    fmt_ms(v.latency.p99),
                    fmt_ms(v.latency.max),
                    format!("{:.2}", v.requests_per_op),
                    errors,
                ]
            }
        })
        .collect();
    if detail {
        table(
            &[
                "operation",
                "count",
                "ops/s",
                "MiB/s",
                "p50",
                "p90",
                "p99",
                "p99.9",
                "max",
                "req/op",
                "retries",
                "throttled",
                "errors",
            ],
            &rows,
            2,
        )
    } else {
        table(
            &[
                "operation",
                "count",
                "ops/s",
                "p50",
                "p99",
                "max",
                "req/op",
                "errors",
            ],
            &rows,
            2,
        )
    }
}

fn status_summary(status: &[(u16, u64)]) -> String {
    status
        .iter()
        .map(|(c, n)| {
            let label = if *c == 0 {
                "err".to_owned()
            } else {
                c.to_string()
            };
            let t = format!("{label}×{n}");
            if *c == 0 || *c >= 400 { red(&t) } else { t }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `p50/p99` of two values in ms.
fn p50_p99(p50: f64, p99: f64) -> String {
    format!("{}/{}", fmt_ms(p50), fmt_ms(p99))
}

/// Backend requests: compact columns by default (the app's: ttfb and total p50/p99, bytes
/// down/up, statuses), every stage's p50/p99 with `detail`.
pub(crate) fn apis_table(r: &Report, detail: bool) -> String {
    // No share of warm requests where the connections were not observed (the operator's own
    // HTTP client): unknown is not 0 %.
    let observed = r.connections.observed();
    let warm = |ratio: f64| {
        if observed {
            percent(ratio, 0)
        } else {
            "-".to_owned()
        }
    };
    if detail {
        // Busiest first, as the compact table (`view::apis`).
        let mut apis: Vec<&ApiStats> = r.apis.iter().filter(|a| a.count > 0).collect();
        apis.sort_by_key(|a| std::cmp::Reverse(a.count));
        let rows: Vec<Vec<String>> = apis
            .into_iter()
            .map(|a| {
                let st = &a.stages;
                let q = |q: &crate::trace::Quantiles| p50_p99(q.p50, q.p99);
                let mut status: Vec<(u16, u64)> = a.status.iter().map(|(k, v)| (*k, *v)).collect();
                status.sort_by_key(|s| std::cmp::Reverse(s.1));
                vec![
                    a.api.label().to_owned(),
                    a.count.to_string(),
                    warm(a.reused_ratio),
                    q(&st.queue),
                    if st.connect.count > 0 {
                        q(&st.connect)
                    } else {
                        "-".into()
                    },
                    q(&st.send),
                    q(&st.ttfb),
                    q(&st.body),
                    q(&st.stall),
                    q(&st.total),
                    format!("{}/{}", fmt_bytes(a.bytes_down), fmt_bytes(a.bytes_up)),
                    status_summary(&status),
                ]
            })
            .collect();
        return table(
            &[
                "request", "count", "warm", "queue", "connect", "send", "ttfb", "body", "stall",
                "total", "down/up", "status",
            ],
            &rows,
            2,
        );
    }
    let rows: Vec<Vec<String>> = super::view::apis(r)
        .iter()
        .map(|a| {
            vec![
                a.api.clone(),
                a.requests_count.to_string(),
                warm(a.reused_ratio),
                p50_p99(a.ttfb_p50_ms, a.ttfb_p99_ms),
                p50_p99(a.total_p50_ms, a.total_p99_ms),
                format!("{}/{}", fmt_bytes(a.down_bytes), fmt_bytes(a.up_bytes)),
                status_summary(&a.status),
            ]
        })
        .collect();
    table(
        &[
            "request", "count", "warm", "ttfb", "total", "down/up", "status",
        ],
        &rows,
        2,
    )
}

/// The full report of a report without trace rows.
pub(crate) fn render(r: &Report) -> String {
    render_with(r, None, false, None)
}

/// The full report of a run (`oprobe runs show`), fitting 80 columns.
#[cfg(test)]
pub(crate) fn render_run(run: &Run) -> String {
    render_with(&run.report, Some(run), false, None)
}

/// The full report; `detail` adds every column, per-stage and per-verb breakdowns, remote
/// addresses, the per-second timeline, effective knobs and the five slowest operations.
pub(crate) fn render_run_with(run: &Run, detail: bool) -> String {
    let insight = detail
        .then(|| super::insight::Insight::of(run, None))
        .flatten();
    render_with(&run.report, Some(run), detail, insight.as_ref())
}

fn kv(out: &mut String, k: &str, v: &str) {
    let _ = writeln!(out, "  {} {v}", dim(&format!("{k:<11}")));
}

fn render_with(
    r: &Report,
    run: Option<&Run>,
    detail: bool,
    insight: Option<&super::insight::Insight>,
) -> String {
    let mut out = String::new();
    let sm = &r.summary;

    // Identity.
    let _ = writeln!(
        out,
        "{} {}",
        bold(&r.made_by()),
        dim(&format!("· run {}", r.run.id))
    );
    let _ = writeln!(
        out,
        "{} {}",
        bold(&r.target.display),
        dim(&r
            .target
            .name
            .as_ref()
            .map(|n| format!("(target {n})"))
            .unwrap_or_default())
    );
    let _ = writeln!(
        out,
        "{}",
        dim(&format!(
            "{} · {:.1}s {} · {} · {}",
            r.workload_label(),
            r.run.window_s,
            if r.is_trace() { "recorded" } else { "measured" },
            if r.is_trace() {
                format!("{} requests", r.connections.requests)
            } else if let Some(rate) = r.workload.rate_per_s {
                format!("open loop {} ops/s", (rate * 100.0).round() / 100.0)
            } else {
                format!("{} workers", r.spec.profile.workload.concurrency)
            },
            r.run.started_at
        ))
    );
    if let Some(ep) = &r.target.endpoint {
        let _ = writeln!(
            out,
            "{}",
            dim(&format!(
                "endpoint {ep}{}",
                r.target
                    .proxy
                    .as_ref()
                    .map(|p| format!(" via proxy {p}"))
                    .unwrap_or_default()
            ))
        );
    }
    if r.is_partial() {
        let reason = r
            .run
            .partial
            .as_ref()
            .map_or("interrupted", |p| p.reason.as_str());
        let _ = writeln!(
            out,
            "{} {}",
            badge(&format!("PARTIAL · {reason}"), "43;30"),
            yellow("stopped early: a shorter window than configured")
        );
    }
    for w in &r.warnings {
        let _ = writeln!(out, "{} {}", yellow("warning:"), w);
    }
    let _ = writeln!(
        out,
        "\n{} {}",
        verdict_badge(r.verdict.level),
        bold(&r.verdict.headline)
    );

    section(&mut out, "KEY NUMBERS");
    kv(
        &mut out,
        "throughput",
        &format!(
            "{:.1} ops/s · {:.1} MiB/s {}",
            sm.ops_per_s,
            sm.mib_per_s,
            dim(&if sm.failed_ops > 0 {
                format!(
                    "(successful ops; {:.1} attempted/s · read {:.1} / write {:.1})",
                    sm.attempted_ops_per_s, sm.read_mib_per_s, sm.write_mib_per_s
                )
            } else {
                format!(
                    "(read {:.1} / write {:.1})",
                    sm.read_mib_per_s, sm.write_mib_per_s
                )
            })
        ),
    );
    kv(
        &mut out,
        "latency",
        &format!(
            "p50 {} · p99 {} · p99.9 {} · max {}",
            fmt_ms(sm.latency.p50),
            fmt_ms(sm.latency.p99),
            fmt_ms(sm.latency.p999),
            fmt_ms(sm.latency.max)
        ),
    );
    kv(
        &mut out,
        "errors",
        &format!(
            "{} {} ({}) · {}",
            if sm.failed_ops > 0 {
                red(&sm.failed_ops.to_string())
            } else {
                "0".into()
            },
            // Of retries that are not linked, each attempt is an operation of its own.
            if crate::analysis::findings::unsettled(r) > 0 {
                "failed attempts"
            } else {
                "failed ops"
            },
            percent(sm.error_rate, 2),
            if r.resilience.throttled_responses > 0 {
                red(&format!(
                    "{} throttled ({} of requests, {} of ops)",
                    r.resilience.throttled_responses,
                    percent(sm.throttled_request_ratio, 2),
                    percent(sm.throttled_op_ratio, 2)
                ))
            } else {
                "0 throttled".into()
            }
        ),
    );
    let view = super::view::ProfileView::of(r, run);
    // Resilience: the app's Retries section in one line.
    kv(&mut out, "resilience", &{
        let line = view.retry.line();
        if view.retry.quiet() { dim(&line) } else { line }
    });
    if let Some(note) = view.retry.unlinked_note() {
        let _ = writeln!(out, "  {}", dim(note));
    }
    // A corrupted object, too many failed operations, a stalled open loop (the run's checks).
    if !r.verdict.problems.is_empty() {
        kv(
            &mut out,
            "checks",
            &red(&format!("✖ {}", r.verdict.problems.join("; "))),
        );
    }
    if let Some(ol) = &r.open_loop {
        kv(
            &mut out,
            "open loop",
            &format!(
                "target {:.0} ops/s · achieved {:.0} · missed {} · lag {}",
                ol.target_rate,
                ol.achieved_rate,
                ol.missed,
                fmt_ms(ol.max_schedule_lag_ms)
            ),
        );
    }
    if let Some(c) = &r.replay {
        kv(&mut out, "replay", &c.line());
    }

    if !view.findings.is_empty() {
        section(&mut out, "FINDINGS");
        // `--detail` keeps every finding whole.
        let (findings, client) = if detail {
            (view.findings.clone(), Vec::new())
        } else {
            super::view::client_aside(view.findings.clone())
        };
        for f in &findings {
            let _ = writeln!(
                out,
                "  {} {} {}",
                severity_icon(f.severity),
                bold(&f.cause),
                dim(&format!("[{}]", f.code))
            );
            for l in wrap_text(&f.evidence, WIDTH - 4) {
                let _ = writeln!(out, "    {}", dim(&l));
            }
            if detail {
                let kv: Vec<String> = f
                    .items
                    .iter()
                    .map(|e| format!("{} {}", e.label, e.value))
                    .collect();
                for l in wrap_text(&kv.join(" · "), WIDTH - 4) {
                    let _ = writeln!(out, "    {}", dim(&l));
                }
            }
            for (i, l) in wrap_text(&format!("remedy: {}", f.remedy_line()), WIDTH - 6)
                .iter()
                .enumerate()
            {
                let _ = writeln!(out, "    {} {l}", if i == 0 { "→" } else { " " });
            }
            if let Some(note) = f.trade_off_text() {
                for (i, l) in wrap_text(note, WIDTH - 10).iter().enumerate() {
                    let _ = writeln!(
                        out,
                        "    {} {l}",
                        dim(if i == 0 { "note:" } else { "     " })
                    );
                }
            }
            if let Some(next) = &f.next {
                let _ = writeln!(out, "    {} {next}", dim("next:"));
            }
        }
        for f in &client {
            let _ = writeln!(
                out,
                "  {} {} {}",
                severity_icon(f.severity),
                f.cause,
                dim(&format!("[{}]", f.code))
            );
        }
        if view
            .findings
            .iter()
            .any(|f| f.next.as_deref().is_some_and(|n| n.contains(" OPERATOR ")))
        {
            for l in wrap_text(crate::model::trace_file::TEST_OPERATOR, WIDTH - 2) {
                let _ = writeln!(out, "  {}", dim(&l));
            }
        }
    }

    if !r.units.is_empty() {
        out.push_str(&units_section(&r.units, detail));
    }

    section(
        &mut out,
        "WHERE THE TIME GOES  (share of operation wall time)",
    );
    out.push_str(&share_bars(&view.time.stages));
    if !view.time.tail.is_empty() {
        let _ = writeln!(out, "  {}", dim("the slowest 1% of operations:"));
        out.push_str(&share_bars(&view.time.tail));
    }
    if detail {
        let p = &r.stages.request_p99;
        let _ = writeln!(
            out,
            "  {}",
            dim(&format!(
                "request p99: queue {} · connect {} · send {} · ttfb {} · body {} · stall {} · total {}",
                fmt_ms(p.queue_ms),
                fmt_ms(p.connect_ms),
                fmt_ms(p.send_ms),
                fmt_ms(p.ttfb_ms),
                fmt_ms(p.body_ms),
                fmt_ms(p.stall_ms),
                fmt_ms(p.total_ms)
            ))
        );
        if !r.stages.per_verb.is_empty() {
            let rows: Vec<Vec<String>> = r
                .stages
                .per_verb
                .iter()
                .map(|v| {
                    let b = &v.breakdown;
                    vec![
                        v.verb.clone(),
                        fmt_ms(b.queue_ms),
                        fmt_ms(b.cache_ms),
                        fmt_ms(b.backend_ms),
                        fmt_ms(b.retry_ms),
                        fmt_ms(b.client_ms),
                    ]
                })
                .collect();
            out.push_str(&table(
                &[
                    "mean per op",
                    "queue",
                    "cache",
                    "backend",
                    "retry",
                    "client",
                ],
                &rows,
                2,
            ));
        }
    }

    if let Some(i) = insight {
        out.push_str(&insight_section(i));
    }

    section(&mut out, "OPERATIONS");
    out.push_str(&verbs_table(&r.verbs, detail));

    if !r.apis.is_empty() {
        section(&mut out, "BACKEND REQUESTS  (p50/p99 per request)");
        out.push_str(&apis_table(r, detail));
        if let Some(w) = view.write_path.as_ref().filter(|w| w.shown()) {
            let _ = writeln!(out, "  {} {}", dim("writes"), w.line());
        }
        if let Some(lp) = &view.list_path {
            let _ = writeln!(out, "  {} {}", dim("lists"), lp.line());
        }
        if detail && r.connections.http2_requests > 0 {
            let _ = writeln!(
                out,
                "  {}",
                dim(
                    "h2: `send` ends when the body is handed to the stream; any flow-control stall sits inside ttfb"
                )
            );
        }
    }

    let c = &view.connections;
    if c.networked() {
        section(&mut out, "CONNECTIONS");
        let _ = writeln!(
            out,
            "  {}{}",
            c.protocol,
            c.proxy
                .as_ref()
                .map(|p| format!(" · via {p}"))
                .unwrap_or_default()
        );
        let _ = writeln!(
            out,
            "  {} · {} · peak {} in flight{}",
            c.dials_line(),
            c.reuse_line(),
            c.peak_inflight_count,
            if c.dial_failures_count > 0 {
                red(&format!(" · {} failed dials", c.dial_failures_count))
            } else {
                String::new()
            }
        );
        if let Some(note) = c.unobserved_note() {
            let _ = writeln!(out, "  {}", dim(note));
        }
        if !c.phases.is_empty() {
            let _ = writeln!(out, "  dial p50/p99 {}", c.phases);
        }
        // The kernel's view: whether the network or the server is the limit.
        if let Some(t) = &c.tcp {
            let _ = writeln!(out, "  {} {}", dim("tcp"), t.line());
        }
        if detail {
            if let Some(t) = &c.tls_handshakes {
                let _ = writeln!(out, "  {} {}", dim("tls"), t.line());
            }
            if let Some(s) = &c.cold_start {
                let _ = writeln!(out, "  {} {}", dim("cold start"), s.line());
            }
        }
        let remote_addrs = &c.remote_addrs;
        if detail && !r.network.remotes.is_empty() {
            let rows: Vec<Vec<String>> = r
                .network
                .remotes
                .iter()
                .map(|x| {
                    vec![
                        x.remote.clone(),
                        x.requests_count.to_string(),
                        x.errors_count.to_string(),
                        fmt_bytes(x.bytes_down),
                        fmt_ms(x.p50_ms),
                        fmt_ms(x.p99_ms),
                    ]
                })
                .collect();
            out.push_str(&table(
                &["remote", "requests", "errors", "down", "p50", "p99"],
                &rows,
                2,
            ));
        } else if !remote_addrs.is_empty() {
            let _ = writeln!(
                out,
                "  {}",
                dim(&format!("remote {}", remote_addrs.join(", ")))
            );
        }
    }

    section(&mut out, "BYTES & AMPLIFICATION");
    let b = &r.bytes;
    let _ = writeln!(
        out,
        "  read {} · write {} · backend down {} · up {}",
        fmt_bytes(b.logical_read),
        fmt_bytes(b.logical_write),
        fmt_bytes(b.backend_down),
        fmt_bytes(b.backend_up),
    );
    let _ = writeln!(
        out,
        "  read amplification {:.2}× · over-read {:.2}× · {:.2} requests/op",
        b.read_amplification, b.overread_ratio, b.request_amplification,
    );
    if b.wire_rx + b.wire_tx > 0 {
        let _ = writeln!(
            out,
            "  wire rx {} · tx {}",
            fmt_bytes(b.wire_rx),
            fmt_bytes(b.wire_tx),
        );
    }
    if let Some(cv) = &view.cache {
        let _ = writeln!(out, "  cache {}", cv.line());
    }
    if r.integrity.verified + r.integrity.corrupted > 0 {
        let _ = writeln!(
            out,
            "  integrity {} {} verified{}",
            if r.integrity.corrupted == 0 {
                green("✓")
            } else {
                red("✖")
            },
            r.integrity.verified,
            if r.integrity.corrupted > 0 {
                red(&format!(", {} CORRUPTED", r.integrity.corrupted))
            } else {
                String::new()
            }
        );
    }

    if detail && !r.timeline.is_empty() {
        out.push_str(&timeline_section(&super::view::TimelineView::of(r)));
    }
    if detail {
        out.push_str(&spread_section(&super::view::SpreadView::of(r)));
    }

    if let Some(run) = run {
        let n = super::view::SLOWEST_COUNT;
        let slow: Vec<&OpRow> = r
            .slowest
            .iter()
            .filter_map(|id| run.op(*id))
            .take(n)
            .collect();
        if !slow.is_empty() {
            section(
                &mut out,
                if n > 1 {
                    "SLOWEST OPERATIONS"
                } else {
                    "SLOWEST OPERATION"
                },
            );
            for op in slow {
                let reqs = run.requests_of(op.op_id());
                out.push_str(&slow_op_block(op, &reqs, detail));
            }
        }
    }

    if detail {
        section(
            &mut out,
            "OPERATOR  (layers innermost first; ← the findings they remedy)",
        );
        let _ = writeln!(out, "  {}", view.operator.url);
        let undeclared = |r: &Report| (r.warnings.iter()).any(|w| w == crate::replay::UNDECLARED);
        let layers: &[_] = if r.is_trace() && undeclared(r) {
            let _ = writeln!(
                out,
                "  {}",
                dim(
                    "layers and options not declared: the trace saw the requests, not the application's operator"
                )
            );
            &[]
        } else {
            &view.operator.layers
        };
        for l in layers {
            let mark = if l.remedy_of.is_empty() {
                String::new()
            } else {
                yellow(&format!("  ← {}", l.remedy_of.join(", ")))
            };
            match &l.rust {
                Some(code) => {
                    let _ = writeln!(out, "  {} {code}{mark}", green("●"));
                    // What it did in this run, beside what it is.
                    let did = insight
                        .and_then(|i| i.layers.as_ref())
                        .and_then(|e| e.line(&l.name));
                    if let Some(did) = did {
                        let _ = writeln!(out, "      {}", dim(&did));
                    }
                }
                None => {
                    let _ = writeln!(out, "  {} {}{mark}", dim("○"), dim(&l.name));
                }
            }
        }
        let opts: Vec<String> = view
            .operator
            .options
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .filter(|_| !r.is_trace())
            .collect();
        for l in wrap_text(&opts.join(" · "), WIDTH - 4) {
            let _ = writeln!(out, "  {}", dim(&l));
        }
        section(&mut out, "CONFIGURATION");
        let w = &r.workload;
        if r.is_trace() {
            let _ = writeln!(
                out,
                "  workload   {} · the application's own traffic (oprobe drove nothing; written by oprobe-trace {})",
                r.workload_label(),
                r.run.oprobe_version
            );
        } else {
            let _ = writeln!(
                out,
                "  workload   {} · {} objects × {} · access {} · seed {}",
                w.preset,
                w.dataset.objects_count,
                fmt_bytes(w.dataset.object_size_bytes),
                w.access,
                w.seed
            );
        }
        if let Some(w) = &view.write_path {
            let _ = writeln!(out, "  writes     {}", w.line());
        }
        for (k, v) in &r.target.options {
            let _ = writeln!(out, "  option     {k}={v}");
        }
        let h = &r.run.host;
        if !h.os.is_empty() {
            let _ = writeln!(
                out,
                "  host       {}/{} · {} CPUs · {}",
                h.os, h.arch, h.cpus_count, h.hostname_hash
            );
        }
        let t = &r.run.trace;
        let _ = writeln!(
            out,
            "  trace      {} of {} requests, {} of {} ops kept{}",
            t.requests_kept_count,
            t.requests_seen_count,
            t.ops_kept_count,
            t.ops_seen_count,
            if r.run.sampled { " (sampled)" } else { "" }
        );
    }

    // A production trace wrote nothing: there is no cleanup to report.
    if !r.is_trace() {
        cleanup_section(&mut out, &r.cleanup);
    }

    if !r.run.id.is_empty() {
        let _ = writeln!(
            out,
            "\n{}",
            dim(&format!(
                "more: oprobe show {0} --detail · oprobe show {0} --by stage|api|conn",
                crate::model::spec::shell_quote(r.show_ref())
            ))
        );
    }
    if detail {
        out
    } else {
        out.lines()
            .flat_map(|l| wrap_line(l, WIDTH))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    }
}

/// At most `n` of `v`, evenly spaced, the first and the last among them.
fn spaced<T>(v: &[T], n: usize) -> Vec<&T> {
    if v.len() <= n || n < 2 {
        return v.iter().collect();
    }
    (0..n).map(|i| &v[i * (v.len() - 1) / (n - 1)]).collect()
}

/// What the profile says beyond its totals ([`super::insight::Insight`]), for `--detail`: the
/// stages of each latency band and interval, what more in flight and larger requests buy, the
/// waste and the headroom. (What each layer did is beside the operator.)
/// The units of the application's work, and with `detail` the order of the operations in one of
/// the label that takes the most time.
pub(crate) fn units_section(units: &[crate::trace::UnitStats], detail: bool) -> String {
    use super::units::{UnitOrder, busiest};
    let mut out = String::new();
    section(
        &mut out,
        "UNITS OF WORK  (each call of a label; counts are means per unit)",
    );
    let units = busiest(units);
    let n = |v: f64| format!("{v:.1}");
    let rows: Vec<Vec<String>> = units
        .iter()
        .map(|u| {
            vec![
                u.label.clone(),
                u.units_count.to_string(),
                fmt_ms(u.p50_ms),
                fmt_ms(u.p99_ms),
                n(u.ops_per_unit),
                n(u.requests_per_unit),
                n(u.round_trips_per_unit),
                n(u.waiting_reads_per_unit),
                percent(u.storage_ratio, 0),
                percent(u.held_up_ratio, 0),
            ]
        })
        .collect();
    let head = [
        "unit", "count", "p50", "p99", "ops", "requests", "in a row", "waited", "storage",
        "held up",
    ];
    out.push_str(&table(&head, &rows, 2));
    // One paragraph, wrapped here: 18.2 broke it by hand at 84 columns, and the page broke it
    // again.
    for l in wrap_text(
        "in a row: operations one after another; waited: reads sent only after another read \
         ended; storage: share of the unit with an operation running; held up: units one \
         operation held up, 3 times as long as a typical one and a third of the unit",
        WIDTH - 2,
    ) {
        let _ = writeln!(out, "  {}", dim(&l));
    }
    for u in units.iter().filter(|u| u.held_up_ratio >= 0.05) {
        let _ = writeln!(
            out,
            "  {}: one slow {} held up {} of them, {} of a mean {} (a typical operation takes {})",
            u.label,
            u.held_up_by.as_deref().unwrap_or("operation"),
            percent(u.held_up_ratio, 0),
            fmt_ms(u.held_up_ms_mean),
            fmt_ms(u.mean_ms),
            fmt_ms(u.op_p50_ms)
        );
    }
    let order = units
        .first()
        .and_then(|u| UnitOrder::of(u))
        .filter(|_| detail);
    if let Some(o) = order {
        section(
            &mut out,
            &format!(
                "THE ORDER IN ONE `{}`  ({}; ▒ a read sent after another ended, ▓ slow)",
                o.label,
                fmt_ms(o.duration_ms)
            ),
        );
        const BAR: usize = 40;
        let at = |ms: f64| (ms / o.duration_ms.max(1e-9) * BAR as f64).clamp(0.0, BAR as f64);
        let shown = o.lanes.len().min(24);
        for l in &o.lanes[..shown] {
            let from = (at(l.start_ms) as usize).min(BAR - 1);
            let to = (at(l.start_ms + l.duration_ms).round() as usize).clamp(from + 1, BAR);
            let bar = if l.slow {
                "▓"
            } else if l.waited {
                "▒"
            } else {
                "█"
            }
            .repeat(to - from);
            let _ = writeln!(
                out,
                "  {:<16}{}{}{}  {}",
                format!("{} #{}", l.verb, l.object),
                " ".repeat(from),
                bar,
                " ".repeat(BAR - to),
                fmt_ms(l.duration_ms)
            );
        }
        let more = o.left_out_count + (o.lanes.len() - shown) as u64;
        if more > 0 {
            let _ = writeln!(out, "  {}", dim(&format!("and {more} more")));
        }
    }
    out
}

pub(crate) fn insight_section(i: &super::insight::Insight) -> String {
    use super::insight::{FEW_ROWS, STAGES};
    let mut out = String::new();
    let few = |weak: bool| if weak { "*" } else { "" };
    let mut marked = false;

    section(
        &mut out,
        "WHERE EACH LATENCY BAND'S TIME GOES  (mean operation; the stages add up)",
    );
    // Only the stages something spent time in.
    let used: Vec<usize> = (0..STAGES.len())
        .filter(|s| i.bands.iter().any(|b| b.stages[*s].mean_ms >= 0.0005))
        .collect();
    let mut head = vec!["operations", "count", "mean"];
    head.extend(used.iter().map(|s| STAGES[*s]));
    let rows: Vec<Vec<String>> = i
        .bands
        .iter()
        .map(|b| {
            marked |= b.weak();
            let mut row = vec![
                format!("{}{}", b.label(), few(b.weak())),
                b.ops_count.to_string(),
                fmt_ms(b.mean_ms),
            ];
            row.extend(used.iter().map(|s| fmt_ms(b.stages[*s].mean_ms)));
            row
        })
        .collect();
    out.push_str(&table(&head, &rows, 2));

    if let Some(p) = &i.unit_pace {
        section(
            &mut out,
            "UNITS IN PROGRESS  (on average over the interval, by what they wait for)",
        );
        let _ = writeln!(out, "  {}", p.line());
        if p.intervals.len() > 1 {
            let k = p.intervals.len().div_ceil(20);
            let rows: Vec<Vec<String>> = (p.intervals.chunks(k))
                .map(|c| {
                    let len: f64 = c.iter().map(|t| t.len_s).sum();
                    let mean = |f: fn(&super::units::PaceInterval) -> f64| {
                        c.iter().map(|t| f(t) * t.len_s).sum::<f64>() / len.max(1e-9)
                    };
                    let v = [
                        mean(|t| t.storage_count),
                        mean(|t| t.retry_count),
                        mean(|t| t.own_count),
                    ];
                    let mut row = vec![
                        format!("{:.1}s", c[0].t_s),
                        format!("{:.1}", v.iter().sum::<f64>()),
                    ];
                    row.extend(v.iter().map(|v| format!("{v:.1}")));
                    row
                })
                .collect();
            let head = ["t", "all", "storage", "retry", "own"];
            out.push_str(&table(&head, &rows, 2));
        }
    }

    if i.stage_timeline.len() > 1 {
        section(
            &mut out,
            "OPERATIONS IN EACH STAGE  (on average over the interval)",
        );
        let used: Vec<usize> = (0..STAGES.len())
            .filter(|s| i.stage_timeline.iter().any(|t| t.ops_in_stage[*s] >= 0.05))
            .collect();
        let mut head = vec!["t", "all"];
        head.extend(used.iter().map(|s| STAGES[*s]));
        // Merged, not picked: a row is the mean over what it covers.
        let k = i.stage_timeline.len().div_ceil(20);
        let rows: Vec<Vec<String>> = i
            .stage_timeline
            .chunks(k)
            .map(|c| {
                let len: f64 = c.iter().map(|t| t.len_s).sum();
                let mean = |s: usize| {
                    c.iter().map(|t| t.ops_in_stage[s] * t.len_s).sum::<f64>() / len.max(1e-9)
                };
                let mut row = vec![
                    format!("{:.1}s", c[0].t_s),
                    format!("{:.1}", (0..STAGES.len()).map(mean).sum::<f64>()),
                ];
                row.extend(used.iter().map(|s| format!("{:.1}", mean(*s))));
                row
            })
            .collect();
        out.push_str(&table(&head, &rows, 2));
    }

    if let Some(c) = &i.inflight {
        section(&mut out, "WHAT MORE REQUESTS IN FLIGHT BUY");
        let rows: Vec<Vec<String>> = spaced(&c.points, 12)
            .into_iter()
            .map(|p| {
                vec![
                    p.inflight_count.to_string(),
                    format!("{:.0}", p.served_per_s),
                    p.ttfb_p50_ms.map_or("-".to_owned(), fmt_ms),
                    format!("{:.2}s", p.held_s),
                ]
            })
            .collect();
        out.push_str(&table(
            &["in flight", "served/s", "ttfb p50", "held"],
            &rows,
            2,
        ));
        let _ = writeln!(out, "  {}", dim(&c.sentence()));
    }

    if !i.sizes.is_empty() {
        section(&mut out, "WAIT AND TRANSFER BY REQUEST SIZE  (medians)");
        let rows: Vec<Vec<String>> = i
            .sizes
            .iter()
            .map(|b| {
                let weak = b.requests_count < FEW_ROWS;
                marked |= weak;
                vec![
                    format!(
                        "{} {}–{}{}",
                        b.direction,
                        fmt_bytes(b.from_bytes),
                        fmt_bytes(b.to_bytes),
                        few(weak)
                    ),
                    b.requests_count.to_string(),
                    fmt_ms(b.wait_p50_ms),
                    fmt_ms(b.transfer_p50_ms),
                    b.stream_mib_per_s
                        .map_or("-".to_owned(), |x| format!("{x:.1} MiB/s")),
                ]
            })
            .collect();
        out.push_str(&table(
            &["size", "requests", "wait", "transfer", "one stream"],
            &rows,
            2,
        ));
    }

    section(&mut out, "EFFICIENCY & HEADROOM");
    for l in wrap_text(&i.efficiency.line(), WIDTH - 4) {
        let _ = writeln!(out, "  {l}");
    }
    for l in wrap_text(&i.headroom.line(), WIDTH - 4) {
        let _ = writeln!(out, "  {l}");
    }
    if let Some(c) = &i.connections {
        let _ = writeln!(
            out,
            "  {} connections carried requests, busy {} of their time",
            c.connections_count,
            percent(c.busy_ratio, 0)
        );
    }
    if marked {
        let _ = writeln!(
            out,
            "  {}",
            dim(&format!("* fewer than {FEW_ROWS}: a hint, not a measure"))
        );
    }
    if i.sampled {
        let _ = writeln!(
            out,
            "  {}",
            dim("read from a sample of the operations, each weighted by those it stands for")
        );
    }
    out
}

/// Rows the detailed timeline shows at most: a long run is merged into fewer, longer rows.
pub(crate) const TIMELINE_ROWS: usize = 60;

/// `1 s`, `10 s`, `2 min`.
fn interval_label(s: f64) -> String {
    if s >= 60.0 && (s / 60.0).fract().abs() < 1e-6 {
        format!("{:.0} min", s / 60.0)
    } else if s.fract().abs() < 1e-6 {
        format!("{s:.0} s")
    } else {
        format!("{s:.1} s")
    }
}

/// A count of a series the timeline may not carry (`-` when it does not).
fn cell_u64(v: &[u64], i: usize) -> String {
    v.get(i).map_or("-".to_owned(), u64::to_string)
}

/// The TIMELINE section of `show --detail`: one row per interval (its real length), at most
/// [`TIMELINE_ROWS`] rows.
pub(crate) fn timeline_section(t: &super::view::TimelineView) -> String {
    let mut out = String::new();
    if t.is_empty() {
        return out;
    }
    let (rows_v, merged) = t.downsample(TIMELINE_ROWS);
    // The interval length of the rows (the last one may be shorter: the window's end).
    let mut lens: Vec<f64> = t.len_s.clone();
    lens.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    let base = interval_label(lens.first().copied().unwrap_or(1.0));
    let title = if merged > 1 {
        format!(
            "TIMELINE  ({} rows of {merged} intervals of {base}; p99, p99.9 and max: the worst interval)",
            rows_v.len()
        )
    } else if lens.len() > 1 {
        format!(
            "TIMELINE  (intervals of {base}, then {})",
            interval_label(lens[1])
        )
    } else {
        format!("TIMELINE  (intervals of {base})")
    };
    section(&mut out, &title);
    let rows: Vec<Vec<String>> = (0..rows_v.len())
        .map(|i| {
            vec![
                format!("{:.0}s", rows_v.t_s[i]),
                format!("{:.1}", rows_v.ops_per_s[i]),
                format!("{:.1}", rows_v.mib_per_s[i]),
                fmt_ms(rows_v.p50_ms[i]),
                fmt_ms(rows_v.p99_ms[i]),
                fmt_ms(rows_v.p999_ms[i]),
                fmt_ms(rows_v.max_ms[i]),
                rows_v.errors_count[i].to_string(),
                rows_v.throttled_count[i].to_string(),
                cell_u64(&rows_v.retries_count, i),
                cell_u64(&rows_v.new_connections_count, i),
                rows_v
                    .cpu_ratio
                    .get(i)
                    .copied()
                    .flatten()
                    .map_or("-".to_owned(), |c| percent(c, 0)),
            ]
        })
        .collect();
    out.push_str(&table(
        &[
            "t",
            "ops/s",
            "MiB/s",
            "p50",
            "p99",
            "p99.9",
            "max",
            "errors",
            "throttled",
            "retries",
            "new conns",
            "cpu",
        ],
        &rows,
        2,
    ));
    let _ = writeln!(
        out,
        "  {}",
        dim(
            "errors, throttled, retries, new conns: counts in each row, not rates · cpu: % of one core"
        )
    );
    if let Some(d) = &t.drain {
        let _ = writeln!(
            out,
            "  {}",
            dim(&format!(
                "after the window ({}), in the totals but in no row: requests {}, errors {}, \
                 throttled {}, retries {}, new conns {}",
                fmt_ms(d.len_s * 1000.0),
                d.requests_count,
                d.errors_count,
                d.throttled_count,
                d.retries_count,
                d.new_connections_count,
            ))
        );
    }
    out
}

/// The SPREAD section of `show --detail`: where the traffic went (hot keys, object sizes,
/// prefixes, remotes).
pub(crate) fn spread_section(s: &super::view::SpreadView) -> String {
    let mut out = String::new();
    if s.is_empty() {
        return out;
    }
    section(&mut out, "SPREAD  (where the requests went)");
    let pct = |x: Option<f64>| x.map_or("-".to_owned(), |v| percent(v, 1));
    let ms = |x: Option<f64>| x.map_or("-".to_owned(), fmt_ms);
    let groups: [(&str, &str, &[super::view::Slice]); 6] = [
        ("label", "throttled", &s.labels),
        ("hot key", "of throttling", &s.hot_keys),
        ("object size", "throttled", &s.sizes),
        ("prefix", "throttled", &s.prefixes),
        ("first read / re-read", "throttled", &s.cold_warm),
        ("remote", "throttled", &s.remotes),
    ];
    for (title, thr, slices) in groups {
        if slices.is_empty() {
            continue;
        }
        // Columns no slice fills (a hot key's errors and p99) are left out.
        let (has_thr, has_err, has_p99) = super::view::SpreadView::columns(slices);
        let rows: Vec<Vec<String>> = slices
            .iter()
            .map(|x| {
                let mut row = vec![
                    x.label.clone(),
                    x.requests_count.to_string(),
                    percent(x.share_ratio, 1),
                ];
                if has_thr {
                    // Hot keys carry their share of all throttling, the others their own.
                    row.push(pct(x.throttled_ratio.or(x.throttle_share_ratio)));
                }
                if has_err {
                    row.push(pct(x.error_ratio));
                }
                if has_p99 {
                    row.push(ms(x.p99_ms));
                }
                row
            })
            .collect();
        let mut head = vec![title, "requests", "share"];
        if has_thr {
            head.push(thr);
        }
        if has_err {
            head.push("errors");
        }
        if has_p99 {
            head.push("p99");
        }
        out.push_str(&table(&head, &rows, 2));
    }
    let _ = writeln!(
        out,
        "  {}",
        dim(
            "share: of all requests · of throttling: of all throttled requests · throttled: of the slice's requests · errors: of its operations"
        )
    );
    out
}

fn cleanup_section(out: &mut String, cl: &crate::engine::CleanupSummary) {
    section(out, "CLEANUP");
    if !cl.enabled {
        let _ = writeln!(
            out,
            "  {} test data kept under {} (cleanup was off)",
            yellow("●"),
            cl.prefix
        );
    } else if cl.verified && cl.deleted == 0 && cl.kept_dataset.is_some() && cl.duration_ms == 0.0 {
        let _ = writeln!(out, "  {} read-only run: nothing was written", green("✓"));
    } else if cl.verified {
        let _ = writeln!(
            out,
            "  {} removed {} objects under {} {}",
            green("✓"),
            cl.deleted,
            cl.prefix,
            dim(&format!("({:.0} ms, verified)", cl.duration_ms))
        );
    } else {
        let _ = writeln!(
            out,
            "  {} {} objects remain under {}{} — remove them with your storage tools",
            red("✖"),
            cl.remaining,
            cl.prefix,
            cl.error
                .as_ref()
                .map(|e| format!(" ({e})"))
                .unwrap_or_default()
        );
    }
    if let Some(ds) = &cl.kept_dataset {
        let _ = writeln!(out, "  {}", dim(&format!("dataset left in place: {ds}")));
    }
}

/// Word-wrap plain text to `width` columns.
pub(crate) fn wrap_text(s: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in s.split_whitespace() {
        let wl = display_width(word);
        let cl = display_width(&cur);
        if cl > 0 && cl + 1 + wl > width {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// `2.0–6.0 s`, with the digits a short range needs to show its length (`0.000–0.001 s`,
/// not `0.0–0.0 s`): one decimal, and as many more as the length's first digit lies after.
pub(crate) fn range_span(since_s: f64, until_s: f64) -> String {
    let span = until_s - since_s;
    let decimals = if span > 0.0 {
        ((-span.log10() - 1e-9).ceil() as usize).clamp(1, 6)
    } else {
        6
    };
    format!("{since_s:.decimals$}–{until_s:.decimals$} s")
}

/// `show --since/--until`: one time range of a run, recomputed from its trace rows
/// ([`super::range::RangeView`]): the numbers, where the time went, the verbs, the requests by
/// API and the slowest operations of the range.
#[cfg(test)]
pub(crate) fn range_section(run: &Run, v: &super::range::RangeView) -> String {
    range_section_with(run, v, false)
}

pub(crate) fn range_section_with(run: &Run, v: &super::range::RangeView, detail: bool) -> String {
    let r = &run.report;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} {}",
        bold(&r.made_by()),
        dim(&format!("· run {}", r.run.id))
    );
    let _ = writeln!(
        out,
        "{} {}",
        bold(&r.target.display),
        dim(&format!(
            "· {} of the {:.1} s window",
            range_span(v.since_s, v.until_s),
            r.run.window_s
        ))
    );
    if v.sampled {
        let _ = writeln!(
            out,
            "{}",
            yellow(&format!(
                "rows were sampled ({} kept): counts are estimates, each row weighted by the operations it stands for",
                percent(v.kept_ratio, 0)
            ))
        );
    }
    if v.is_empty() {
        let _ = writeln!(out, "\n  no operation started in this range");
        if v.missed_arrivals_count > 0 {
            let _ = writeln!(
                out,
                "  {} open-loop arrivals due in it never started",
                v.missed_arrivals_count
            );
        }
        return out;
    }
    section(&mut out, "Range");
    kv(
        &mut out,
        "goodput",
        &format!(
            "{:.1} ops/s · {:.1} attempted · {:.2} MiB/s",
            v.goodput_ops_per_s, v.ops_per_s, v.mib_per_s
        ),
    );
    // With arrivals that never started the percentiles are lower bounds, as the whole
    // run's are: "at least".
    let at_least = if v.latency_at_least { "≥ " } else { "" };
    kv(
        &mut out,
        "latency",
        &format!(
            "p50 {at_least}{} · p90 {at_least}{} · p99 {at_least}{} · p99.9 {at_least}{} · max {}",
            fmt_ms(v.p50_ms),
            fmt_ms(v.p90_ms),
            fmt_ms(v.p99_ms),
            fmt_ms(v.p999_ms),
            fmt_ms(v.max_ms)
        ),
    );
    kv(
        &mut out,
        "operations",
        &format!(
            "{} · {} failed ({})",
            v.ops_count,
            v.failed_ops_count,
            percent(v.error_ratio, 2)
        ),
    );
    if v.missed_arrivals_count > 0 {
        kv(
            &mut out,
            "missed",
            &format!(
                "{} open-loop arrivals due in this range never started: the percentiles count each at the least it waited, so they are \"at least\" values (max is of the operations that started)",
                v.missed_arrivals_count
            ),
        );
    }
    kv(
        &mut out,
        "requests",
        &format!(
            "{} · {} retries · {} throttled ({})",
            v.requests_count,
            v.retries_count,
            v.throttled_requests_count,
            percent(v.throttled_request_ratio, 2)
        ),
    );
    if !v.stages.is_empty() {
        section(&mut out, "Where the time went");
        out += &share_bars(&v.stages);
    }
    if v.verbs.len() > 1 {
        section(&mut out, "Verbs");
        let rows: Vec<Vec<String>> = v
            .verbs
            .iter()
            .map(|x| {
                vec![
                    x.verb.clone(),
                    x.ops_count.to_string(),
                    format!("{:.1}", x.ops_per_s),
                    fmt_ms(x.p50_ms),
                    fmt_ms(x.p99_ms),
                    percent(x.error_ratio, 2),
                ]
            })
            .collect();
        out += &table(&["verb", "ops", "ops/s", "p50", "p99", "errors"], &rows, 2);
    }
    if !v.apis.is_empty() {
        section(&mut out, "Requests by API");
        let rows: Vec<Vec<String>> = v
            .apis
            .iter()
            .map(|a| {
                vec![
                    a.api.clone(),
                    a.requests_count.to_string(),
                    a.status
                        .iter()
                        .take(3)
                        .map(|(c, n)| format!("{c}×{n}"))
                        .collect::<Vec<_>>()
                        .join(" "),
                    format!("{}/{}", fmt_ms(a.ttfb_p50_ms), fmt_ms(a.ttfb_p99_ms)),
                    fmt_ms(a.total_p99_ms),
                    a.throttled_count.to_string(),
                ]
            })
            .collect();
        out += &table(
            &[
                "api",
                "requests",
                "status",
                "ttfb p50/p99",
                "p99",
                "throttled",
            ],
            &rows,
            2,
        );
    }
    if detail && let Some(i) = super::insight::Insight::of(run, Some((v.since_s, v.until_s))) {
        out += &insight_section(&i);
    }
    let slow: Vec<&OpRow> = v
        .slowest_op_ids
        .iter()
        .filter_map(|id| run.op(*id))
        .collect();
    if !slow.is_empty() {
        section(&mut out, "Slowest operations in the range");
        let n = if detail {
            slow.len()
        } else {
            super::view::SLOWEST_COUNT
        };
        for op in slow.iter().take(n) {
            out += &slow_op_block(op, &run.requests_of(op.op_id()), detail);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_spread_shows_a_hot_keys_share_of_throttling() {
        use super::super::view::{Slice, SpreadView};
        let s = SpreadView {
            hot_keys: vec![Slice {
                key: "hot/a".into(),
                label: "hot/a".into(),
                requests_count: 120,
                share_ratio: 0.4,
                throttled_ratio: None,
                throttle_share_ratio: Some(0.75),
                error_ratio: None,
                p50_ms: None,
                p99_ms: None,
            }],
            ..Default::default()
        };
        let out = spread_section(&s);
        assert!(out.contains("75.0%"), "{out}");
        // A hot key has no errors and no p99: those columns are left out.
        let head = out.lines().find(|l| l.contains("hot key")).unwrap();
        assert!(!head.contains("errors") && !head.contains("p99"), "{out}");
    }

    use super::*;

    /// The legend of the units is one paragraph within the page (18.2 cut it into short lines).
    #[test]
    fn the_units_legend_wraps_once() {
        crate::report::style::set(false);
        let text = units_section(&[], false);
        let legend: Vec<&str> = text
            .lines()
            .skip_while(|l| !l.trim_start().starts_with("in a row:"))
            .collect();
        assert!(legend.iter().all(|l| display_width(l) <= WIDTH), "{text}");
        // Every line but the last is filled: the next word would not have fitted.
        for w in legend.windows(2) {
            let next = w[1].split_whitespace().next().unwrap();
            assert!(
                display_width(w[0]) + 1 + display_width(next) > WIDTH,
                "{text}"
            );
        }
    }

    /// `show --until 1ms` printed "0.0–0.0 s of the 10.0 s window": a short range reads
    /// with the digits it needs.
    #[test]
    fn a_short_range_reads_as_a_range() {
        assert_eq!(range_span(2.0, 6.0), "2.0–6.0 s");
        assert_eq!(range_span(0.1, 0.2), "0.1–0.2 s");
        assert_eq!(range_span(0.0, 0.001), "0.000–0.001 s");
        assert_eq!(range_span(0.0, 0.05), "0.00–0.05 s");
        assert_eq!(range_span(1.25, 1.5), "1.2–1.5 s");
        assert_eq!(range_span(0.0, 0.00000001), "0.000000–0.000000 s");
        set(false);
        let run = super::super::fixture::run();
        let v = super::super::range::RangeView::of(&run, 0.0, 0.001);
        let text = range_section(&run, &v);
        assert!(
            text.contains("0.000–0.001 s of the 10.0 s window"),
            "{text}"
        );
    }

    /// What the client held back is a caveat on the other findings: one line after them, as in
    /// what `run` prints. `--detail` keeps it whole.
    #[test]
    fn client_bound_takes_one_line_beside_other_findings() {
        set(false);
        let mut run = super::super::fixture::run();
        let finding = |code: &str| crate::model::Finding {
            code: code.into(),
            cause: format!("cause of {code}."),
            evidence: crate::model::Evidence {
                text: format!("evidence of {code}"),
                ..Default::default()
            },
            ..Default::default()
        };
        run.report.findings = ["client_bound", "errors"].map(finding).to_vec();
        let out = render_run_with(&run, false);
        assert!(
            out.contains("cause of client_bound. [client_bound]"),
            "{out}"
        );
        assert!(!out.contains("evidence of client_bound"), "{out}");
        assert!(out.contains("evidence of errors"), "{out}");
        assert!(render_run_with(&run, true).contains("evidence of client_bound"));
        run.report.findings = vec![finding("client_bound")];
        assert!(render_run_with(&run, false).contains("evidence of client_bound"));
    }

    #[test]
    fn full_report_fits_80_columns_and_detail_adds_sections() {
        set(false);
        let mut run = super::super::fixture::run();
        run.report.findings[0].remedy.text = "word ".repeat(60);
        run.report.target.display = format!("s3://{}", "b".repeat(120));
        let text = render_run(&run);
        // Lines wrap at 80 columns; nothing is cut, and a word longer than that stays whole.
        assert!(!text.lines().any(|l| l.ends_with('…')), "{text}");
        assert!(text.contains(&run.report.target.display), "{text}");
        for l in text.lines() {
            assert!(
                display_width(l) <= WIDTH || !l.trim().contains(' '),
                "{} > 80: {l}",
                display_width(l)
            );
        }
        for s in [
            "KEY NUMBERS",
            "FINDINGS",
            "WHERE THE TIME GOES",
            "OPERATIONS",
            "SLOWEST OPERATION",
            "CLEANUP",
            "next: oprobe prove 20261120-143005-a1b2 throttling",
            "remedy: layers.concurrent_limit.http",
            "--detail",
        ] {
            assert!(text.contains(s), "{s}\n{text}");
        }
        run.report.dimensions.size_buckets = vec![crate::model::DimensionSlice {
            key: "64KiB–1MiB".into(),
            requests_count: 1100,
            share_ratio: 1.0,
            throttled_ratio: 0.01,
            p99_ms: 110.0,
            ..Default::default()
        }];
        let detail = render_run_with(&run, true);
        for s in [
            "TIMELINE  (intervals of 1 s)",
            "p99.9",
            "counts in each row",
            "SPREAD",
            "64KiB–1MiB",
            "CONFIGURATION",
            "OPERATOR",
            "SLOWEST OPERATIONS",
        ] {
            assert!(detail.contains(s), "{s}\n{detail}");
        }
        // No SLA line, no label.
        assert!(!text.contains("sla") && !detail.contains("sla "), "{text}");
    }

    /// The connections of a profile whose operator kept its own HTTP client were not
    /// observed: no count of dials, no share of warm requests, in the section or the table.
    #[test]
    fn unobserved_connections_print_not_observed() {
        set(false);
        let mut run = super::super::fixture::run();
        let r = &mut run.report;
        r.connections.requests = 1100;
        r.connections.http1_requests = 1100;
        r.connections.peak_inflight_requests = 8;
        r.apis = vec![crate::trace::ApiStats {
            api: crate::trace::Api::GetObject,
            count: 1100,
            status: [(200, 1100)].into_iter().collect(),
            ..Default::default()
        }];
        for detail in [false, true] {
            let text = render_run_with(&run, detail);
            let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                words.contains("dials not observed · reuse not observed · peak 8 in flight"),
                "{text}"
            );
            assert!(
                words.contains("connecting and sending are part of ttfb"),
                "{text}"
            );
            // The table's warm column has no number either.
            assert!(words.contains("GetObject 1100 - "), "{text}");
            for wrong in ["requests warm", "dialed in the window", "plain"] {
                assert!(!words.contains(wrong), "{wrong}\n{text}");
            }
        }
        // A request of such a profile: answered, on a connection nobody saw.
        let mut q = run.reqs[0].clone();
        (q.status, q.conn_id, q.protocol) = (200, 0, WireProtocol::H1);
        let line = request_line(0, &q, 0, true);
        assert!(line.contains("h1 conn not observed"), "{line}");
        assert!(!line.contains("warm") && !line.contains("conn#"), "{line}");
        // The instrumented client's request names its connection.
        q.conn_id = 7;
        assert!(request_line(0, &q, 0, true).contains("h1 conn#7"), "{line}");
    }

    #[test]
    fn the_report_shows_resilience_connections_writes_and_request_signals() {
        set(false);
        let mut run = super::super::fixture::run();
        let r = &mut run.report;
        r.resilience.retries = 3;
        r.resilience.status_503 = 12;
        r.connections.requests = 1100;
        r.connections.http1_requests = 1100;
        r.network.tcp.kernel = Some(crate::net::stats::TcpKernelStats {
            samples_count: 10,
            connections_count: 4,
            rtt_p50_us: 1_000,
            rtt_p99_us: 2_000,
            ..Default::default()
        });
        r.network.tls.handshakes.handshakes_count = 4;
        r.bytes.logical_write = 1 << 20;
        r.effective_write.write_chunk_size = 8 << 20;
        r.apis = vec![crate::trace::ApiStats {
            api: crate::trace::Api::GetObject,
            count: 1100,
            reused_ratio: 0.99,
            bytes_down: 64 << 20,
            status: [(200, 1088), (503, 12)].into_iter().collect(),
            stages: crate::trace::StageStats {
                ttfb: crate::trace::Quantiles {
                    count: 1100,
                    p50: 3.0,
                    p99: 12.0,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        }];
        // Written in parts: the writes line says the part size and the parts.
        r.apis.push(crate::trace::ApiStats {
            api: crate::trace::Api::UploadPart,
            count: 2,
            bytes_up: 16 << 20,
            ..Default::default()
        });
        r.connections.dialed = 1;
        r.connections.cold_start = Some(crate::trace::ColdStartStats {
            connections_count: 28,
            ..Default::default()
        });
        run.reqs[2].detail = Some(Box::new(crate::model::ReqDetail {
            aborted: true,
            region: Some("eu-west-1".into()),
            ..Default::default()
        }));
        run.report.slowest = vec![2];
        let text = render_run(&run);
        // Lines wrap at 80 columns: compare words.
        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        for s in [
            "resilience 3 retries",
            "503 ×12",
            "BACKEND REQUESTS (p50/p99 per request)",
            "3.00ms/12.0ms",
            "64.0 MiB/0 B",
            "writes part size 8.0 MiB",
            "tcp smoothed rtt p50/p99 1.00ms/2.00ms",
            "2 parts of 8.0 MiB on average",
            // One count of dials, with its window (K18).
            "28 dialed during warm-up · 1 in the window",
            "body incomplete",
        ] {
            assert!(words.contains(s), "{s}\n{text}");
        }
        // The long tail waits for --detail: the region of a request, the TLS handshakes.
        assert!(!text.contains("region eu-west-1"), "{text}");
        assert!(!text.contains("handshakes"), "{text}");
        let detail = render_run_with(&run, true);
        for s in [
            "region eu-west-1",
            "tls 4 handshakes",
            "writes     part size 8.0 MiB",
            "new conns",
            "throttled",
        ] {
            assert!(detail.contains(s), "{s}\n{detail}");
        }
    }

    #[test]
    fn long_lines_wrap_and_are_never_cut() {
        let s = format!("  \x1b[31m{}\x1b[0m tail", "x".repeat(100));
        let w = wrap_line(&s, 10);
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w[0].starts_with("  \x1b[31m"));
        assert_eq!(display_width(&w[0]), 102);
        assert_eq!(w[1], "    tail");
        let cmd = "  more: oprobe show 20261120-143005-a1b2 --detail · oprobe show 20261120-143005-a1b2 --by stage|api|conn";
        let w = wrap_line(cmd, 40);
        assert!(w.iter().all(|l| display_width(l) <= 40), "{w:?}");
        assert_eq!(
            w.iter().map(|l| l.trim()).collect::<Vec<_>>().join(" "),
            cmd.trim()
        );
        assert_eq!(wrap_text("a bb ccc dddd", 6), vec!["a bb", "ccc", "dddd"]);
    }
}
