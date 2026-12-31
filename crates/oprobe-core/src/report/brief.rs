//! The brief result of `oprobe run` (design v6 §8): one screen — the verdict line, at most
//! three findings (cause · evidence · remedy path · `next: oprobe prove RUN CODE`), the key
//! numbers, and where the full profile is. No sizing numbers: prove sizes the remedy.
//!
//! The brief wraps to the terminal width (or 100 columns off a terminal, `COLUMNS` when set;
//! [`style::term_width`]) and never truncates: prose wraps at words, and `next` commands are
//! printed whole on their own line so they can be copied. Everything it says comes from the
//! presentation model ([`super::view`]).

use super::Report;
use super::style::*;
use super::view::{FindingView, NumbersView, VerdictView};
use crate::util::fmt_ms;

/// Render the brief result of a run, for this terminal.
pub(crate) fn render(r: &Report) -> String {
    render_width(r, term_width())
}

fn confidence(c: crate::analysis::capacity::Confidence) -> &'static str {
    match c {
        crate::analysis::capacity::Confidence::Low => "low confidence",
        crate::analysis::capacity::Confidence::Medium => "medium confidence",
        crate::analysis::capacity::Confidence::High => "high confidence",
    }
}

/// The key numbers on one line.
pub(crate) fn numbers_line(n: &NumbersView) -> String {
    let mut s = format!(
        "{:.1} ops/s · {:.1} MiB/s · p50 {} · p99 {} · errors {}",
        n.goodput_ops_per_s,
        n.mib_per_s,
        fmt_ms(n.p50_ms),
        fmt_ms(n.p99_ms),
        crate::util::percent(n.error_ratio, 2)
    );
    if n.throttled_requests_count > 0 {
        s += &format!(
            " · {} of requests throttled",
            crate::util::percent(n.throttled_request_ratio, 2)
        );
    }
    s
}

/// [`render`] for `width` columns.
pub(crate) fn render_width(r: &Report, width: usize) -> String {
    let width = width.max(40);
    let v = VerdictView::of(r);
    // What the client itself held back is a caveat on the others, not a change to make beside
    // them: one line after them.
    let (client, findings): (Vec<FindingView>, Vec<FindingView>) = super::view::findings(r)
        .into_iter()
        .partition(|f| f.code == "client_bound");
    let (client, findings) = if findings.is_empty() {
        (findings, client)
    } else {
        (client, findings)
    };
    let mut lines: Vec<String> = Vec::new();
    let prose = |lines: &mut Vec<String>,
                 text: &str,
                 first: &str,
                 rest: &str,
                 paint: fn(&str) -> String| {
        for (i, l) in wrap_text(text, width, first, rest).into_iter().enumerate() {
            let indent = if i == 0 { first } else { rest };
            let body = l.strip_prefix(indent).unwrap_or(&l);
            lines.push(format!("{indent}{}", paint(body)));
        }
    };
    let badge = super::terminal::verdict_badge(v.level);
    let badge_pad = " ".repeat(display_width(&badge) + 1);
    for (i, l) in wrap_text(&v.headline, width, &badge_pad, "  ")
        .into_iter()
        .enumerate()
    {
        if i == 0 {
            lines.push(format!("{badge} {}", bold(l.trim_start())));
        } else {
            lines.push(format!("  {}", bold(l.trim_start())));
        }
    }
    prose(
        &mut lines,
        &format!(
            "{} · {} · {:.1} s · run {}",
            v.operator, v.preset, v.window_s, v.run_id
        ),
        "  ",
        "  ",
        dim,
    );
    if let Some(p) = &v.partial {
        lines.push(yellow(&format!("  partial: {p}")));
    }
    for (i, f) in findings.iter().take(3).enumerate() {
        let icon = super::terminal::severity_icon(f.severity);
        prose(
            &mut lines,
            &match f.card(&v.headline).cause {
                // The headline already says it (9.7 U1: printed twice, as the app never did).
                None => format!("{} {} ({})", i + 1, f.code, confidence(f.confidence)),
                Some(cause) => format!(
                    "{} {} ({}) — {}",
                    i + 1,
                    f.code,
                    confidence(f.confidence),
                    cause
                ),
            },
            &format!("  {icon} "),
            "      ",
            |s| s.to_owned(),
        );
        if !f.evidence.is_empty() {
            prose(&mut lines, &f.evidence, "      ", "      ", dim);
        }
        let remedy = match &f.remedy_path {
            Some(_) => format!(
                "remedy: {} — {} ({})",
                f.remedy_label(),
                f.remedy,
                f.remedy_opendal
            ),
            None => format!("remedy: {}", f.remedy),
        };
        prose(&mut lines, &remedy, "      ", "        ", |s| s.to_owned());
        // What the remedy costs, where the user decides whether to prove it (9.6: only `show`
        // and the app said it). `prove` measures the cost itself (requests per operation,
        // bytes moved per byte).
        if let Some(note) = f.trade_off_text() {
            prose(
                &mut lines,
                &format!("note: {note}"),
                "      ",
                "        ",
                dim,
            );
        }
        if let Some(c) = &f.next {
            // Whole, on its own line: a command is copied, never cut or wrapped.
            lines.push(format!("      {} {c}", dim("next:")));
        }
    }
    for f in &client {
        prose(
            &mut lines,
            &format!("{}: {}", f.code, f.cause),
            &format!("  {} ", super::terminal::severity_icon(f.severity)),
            "      ",
            |s| s.to_owned(),
        );
    }
    // One command for all of them; a finding's own proves it alone.
    if findings
        .iter()
        .filter(|f| {
            f.next
                .as_deref()
                .is_some_and(|n| n.starts_with("oprobe prove"))
        })
        .count()
        > 1
    {
        let step = crate::app::next::prove(&v.run_id);
        prose(&mut lines, &format!("{}:", step.title), "  ", "  ", dim);
        lines.push(format!("  {} {}", dim("next:"), step.cli));
    }
    if let Some(c) = &v.ceiling_command {
        // A clean run: nothing to add at this load, and where to look for the ceiling.
        prose(
            &mut lines,
            "no layer to add at this load; to look for the ceiling:",
            "  ",
            "  ",
            dim,
        );
        lines.push(format!("  {} {c}", dim("next:")));
    }
    if findings.len() > 3 {
        lines.push(dim(&format!(
            "  … {} more findings: oprobe show {} --detail",
            findings.len() - 3,
            v.run_id
        )));
    }
    prose(
        &mut lines,
        &numbers_line(&NumbersView::of(r)),
        "  ",
        "  ",
        |s| s.to_owned(),
    );
    // Whether a replay did the recorded work (18.2 said it only in the full profile).
    if let Some(c) = &r.replay {
        prose(
            &mut lines,
            &format!("replay: {}", c.line()),
            "  ",
            "    ",
            if c.matched { |s| s.to_owned() } else { yellow },
        );
    }
    if !v.problems.is_empty() {
        prose(
            &mut lines,
            &format!("✖ {}", v.problems.join("; ")),
            "  ",
            "    ",
            red,
        );
    }
    lines.push(dim(&format!(
        "  full profile: oprobe show {} --detail · terms: {}",
        v.run_id,
        crate::util::glossary_url()
    )));
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Finding;

    /// A replay says whether it did the recorded work where its result is read, in the text
    /// and in `run -o json` (18.2: only `--detail` and `show` did, whatever the README said).
    #[test]
    fn a_replay_says_whether_it_matched() {
        set(false);
        let mut r = crate::report::fixture::report();
        assert!(!render_width(&r, 100).contains("replay:"));
        r.replay = Some(crate::replay::ReplayCheck {
            matched: false,
            reasons: vec!["90 of 100 operations".into()],
            ..Default::default()
        });
        let out = render_width(&r, 100);
        assert!(
            out.contains("  replay: does not match the recording: 90 of 100 operations"),
            "{out}"
        );
        let brief = serde_json::to_value(crate::app::RunBrief::of(&r)).unwrap();
        assert_eq!(brief["replay"]["matched"], false, "{brief}");
    }

    /// `client_bound` beside other findings is one line, and takes none of the three places.
    #[test]
    fn client_bound_takes_one_line_beside_other_findings() {
        set(false);
        let mut r = crate::report::fixture::report();
        let finding = |code: &str| Finding {
            code: code.into(),
            cause: format!("cause of {code}."),
            evidence: crate::model::Evidence {
                text: format!("evidence of {code}"),
                ..Default::default()
            },
            ..Default::default()
        };
        r.findings = ["client_bound", "errors", "tail_stragglers", "small_ranges"]
            .map(finding)
            .to_vec();
        let out = render_width(&r, 100);
        assert!(
            out.contains("client_bound: cause of client_bound."),
            "{out}"
        );
        assert!(!out.contains("evidence of client_bound"), "{out}");
        assert!(out.contains("3 small_ranges"), "{out}");
        // Alone, it is the finding.
        r.findings = vec![finding("client_bound")];
        assert!(render_width(&r, 100).contains("evidence of client_bound"));
    }

    /// A clean run says there is nothing to add at this load and names one next step: the
    /// same run at four times the concurrency, or twice the rate of an open loop (9.4: it
    /// ended at "No finding").
    #[test]
    fn a_clean_run_names_where_to_look_for_the_ceiling() {
        set(false);
        let mut r = crate::report::fixture::report();
        r.findings.clear();
        r.run.partial = None;
        r.summary.ops = 1000;
        r.spec =
            crate::model::RunSpec::new(&crate::config::Profile::from_url("memory://"), "memory://");
        r.spec.profile.workload.concurrency = 8;
        let out = render_width(&r, 100);
        assert!(out.contains("no layer to add at this load"), "{out}");
        let next = out.lines().find(|l| l.contains("next:")).unwrap();
        assert!(
            next.contains("oprobe run memory://") && next.contains("-c 32"),
            "{next}"
        );
        r.spec.profile.workload.rate = Some(500.0);
        let next = render_width(&r, 100)
            .lines()
            .find(|l| l.contains("next:"))
            .map(str::to_owned)
            .unwrap();
        assert!(next.contains("--rate 1000"), "{next}");
        // A finding: its own next step, no ceiling line.
        r.findings.push(Finding::default());
        assert!(!render_width(&r, 100).contains("no layer to add"));
    }

    /// The next step of a run of an operator file does not repeat what the file says: 9.9
    /// added `--set layers.tail_cut=on` and the retry values of a proven `op.toml` to its own
    /// command (V3).
    #[test]
    fn the_ceiling_command_does_not_repeat_the_operator_file() {
        set(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("op.toml");
        let mut op = crate::operator::OperatorSpec::from_url("lab://demo");
        op.set("layers.tail_cut", "on").unwrap();
        op.set("layers.retry.min_delay", "20ms").unwrap();
        std::fs::write(&path, op.to_toml()).unwrap();
        let op = crate::operator::OperatorSpec::load(&path).unwrap();
        let mut r = crate::report::fixture::report();
        r.findings.clear();
        r.run.partial = None;
        r.summary.ops = 1000;
        let file = path.display().to_string();
        r.spec = crate::model::RunSpec::new(&crate::config::Profile::from_operator(op), &file);
        let out = render_width(&r, 400);
        let next = out.lines().find(|l| l.contains("next:")).unwrap();
        assert!(next.contains(&file), "{next}");
        assert!(!next.contains("layers."), "{next}");
    }

    /// 9.7 U1: the first finding's cause is not printed again under the headline that says it.
    #[test]
    fn the_brief_says_the_headline_once() {
        set(false);
        let mut r = crate::report::fixture::report();
        let cause = "3.2% of GetObject requests wait far longer for the server's first byte";
        r.findings = vec![Finding {
            code: "tail_stragglers".into(),
            cause: cause.into(),
            ..Default::default()
        }];
        r.verdict.headline = format!("{cause}.");
        let out = render_width(&r, 200);
        assert_eq!(out.matches("wait far longer").count(), 1, "{out}");
        assert!(out.contains("1 tail_stragglers ("), "{out}");
    }

    /// 9.6: a remedy with a cost says it where the user decides whether to prove it.
    #[test]
    fn a_remedy_with_a_cost_names_it_in_the_brief() {
        set(false);
        let mut r = crate::report::fixture::report();
        r.findings = vec![Finding {
            code: "tail_stragglers".into(),
            remedy: crate::model::Remedy {
                path: Some("layers.tail_cut".into()),
                text: "re-issue requests far slower than their peers".into(),
                ..Default::default()
            },
            ..Default::default()
        }];
        let out = render_width(&r, 100);
        let flat: String = out.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains("note: each cut request is sent again"),
            "{out}"
        );
        r.findings[0].remedy.path = Some("layers.concurrent_limit.http".into());
        assert!(!render_width(&r, 100).contains("note:"));
    }

    #[test]
    fn brief_wraps_to_the_width_and_never_truncates() {
        set(false);
        let mut r = crate::report::fixture::report();
        r.run.id = "20261120-143005-a1b2".into();
        r.verdict.headline = "x".repeat(200);
        r.verdict.problems = vec!["y".repeat(300); 2];
        for _ in 0..10 {
            r.findings.push(Finding {
                code: "throttling".into(),
                cause: "c".repeat(120),
                remedy: crate::model::Remedy {
                    path: Some("layers.concurrent_limit.http".into()),
                    text: "a".repeat(120),
                    next: Some("oprobe prove 20261120-143005-a1b2 throttling".into()),
                    ..Default::default()
                },
                ..Default::default()
            });
        }
        for width in [40, 80, 100, 160] {
            let out = render_width(&r, width);
            for l in out.lines() {
                if l.contains("oprobe ") {
                    continue;
                }
                assert!(
                    display_width(l) <= width,
                    "{} > {width}: {l}",
                    display_width(l)
                );
            }
            let flat: String = out.split_whitespace().collect();
            assert!(flat.contains(&"x".repeat(200)), "{out}");
            assert!(flat.contains(&"a".repeat(120)), "{out}");
        }
        let out = render_width(&r, 100);
        assert!(out.contains("next: oprobe prove 20261120-143005-a1b2 throttling"));
        assert!(out.contains("oprobe show 20261120-143005-a1b2 --detail"));
        // The terms link to the glossary of this version (U5).
        assert!(
            out.contains(&format!(
                "terms: https://github.com/hxddh/oprobe/blob/v{}/docs/concepts.md#glossary",
                env!("CARGO_PKG_VERSION")
            )),
            "{out}"
        );
        // At most three findings.
        assert_eq!(out.matches("remedy:").count(), 3, "{out}");
    }

    #[test]
    fn the_brief_names_the_remedy_path_and_no_sizing_number() {
        set(false);
        let r = crate::report::fixture::report();
        let out = render_width(&r, 100);
        assert!(
            out.contains("remedy: layers.concurrent_limit.http + layers.retry.jitter"),
            "{out}"
        );
        let remedy = out.lines().find(|l| l.contains("remedy:")).unwrap();
        assert!(!remedy.chars().any(|c| c.is_ascii_digit()), "{remedy}");
        assert!(out.lines().count() <= 24, "{out}");
    }
}
