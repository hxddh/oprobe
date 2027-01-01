//! The run history: list, show and remove stored runs (`oprobe show`).

use anyhow::Result;
use schemars::JsonSchema;
use serde::Serialize;

use super::{App, RunRef};
use crate::errors::{ErrorCode, OprobeError};
use crate::model::Run;
use crate::model::VerdictLevel;
use crate::output::CommandOutput;
use crate::report::style::{bold, dim, green, red, yellow};
use crate::report::terminal;
use crate::store::RunSummary;
use crate::util::fmt_ms;

/// One stored prove (`<id>.prove.json`).
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct ProveSummary {
    pub prove_id: String,
    /// The run whose operator was changed.
    pub run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finding: Option<String>,
    /// A proof of the whole operator (`oprobe prove RUN`): the findings whose changes it kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept: Option<Vec<String>>,
    pub objective: super::prove::ProveObjective,
    pub verdict: super::prove::ProveVerdict,
    /// The objective's relative change (estimate).
    pub objective_delta_ratio: f64,
    /// The change as `PATH=VALUE` pairs.
    pub change: Vec<String>,
}

/// Result of `oprobe show --list`: the runs you made, newest first, and the proves; prove
/// trials are hidden unless `--all` (U4).
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct RunList {
    pub runs: Vec<RunSummary>,
    /// Runs listed in total before `-n` (the list may be limited).
    pub total_count: u64,
    /// Prove trial runs not listed (`--all` lists them).
    pub hidden_trials_count: u64,
    pub proves: Vec<ProveSummary>,
    /// Proves stored in total before `-n` (the list may be limited).
    pub proves_total_count: u64,
}

impl CommandOutput for RunList {
    fn next(&self) -> Vec<crate::output::NextStep> {
        match self.runs.first() {
            Some(r) => vec![crate::app::next::show(&r.id)],
            None => vec![crate::output::NextStep::new(
                "measure a local lab target",
                "oprobe run lab://demo -d 5s",
            )],
        }
    }

    fn text(&self) -> String {
        if self.runs.is_empty() {
            return format!("no runs yet — try {}\n", bold("oprobe demo"));
        }
        let now = std::time::SystemTime::now();
        let rows: Vec<Vec<String>> = self
            .runs
            .iter()
            .map(|r| {
                let level = r.verdict_level.label();
                let verdict = match r.verdict_level {
                    VerdictLevel::Ok => green(level),
                    VerdictLevel::Review => level.to_owned(),
                    VerdictLevel::Attention => yellow(level),
                    VerdictLevel::Critical => red(level),
                };
                vec![
                    r.id.clone(),
                    r.target_name
                        .clone()
                        .unwrap_or_else(|| crate::util::display_url(&r.target_display)),
                    when(&r.id, now),
                    format!("{:.0}s", r.window_s),
                    if r.partial.is_some() {
                        format!("{verdict}*")
                    } else {
                        verdict
                    },
                    format!("{:.1}", r.ops_per_s),
                    fmt_ms(r.p99_ms),
                ]
            })
            .collect();
        let mut o = crate::report::style::table(
            &["run", "target", "when", "window", "verdict", "ops/s", "p99"],
            &rows,
            0,
        );
        if self.runs.iter().any(|r| r.partial.is_some()) {
            o += &dim("* stopped early (partial run)\n");
        }
        if !self.proves.is_empty() {
            o += "\n";
            let rows: Vec<Vec<String>> = self
                .proves
                .iter()
                .map(|p| {
                    vec![
                        p.prove_id.clone(),
                        p.run_id.clone(),
                        match (&p.kept, &p.finding) {
                            (Some(k), _) if k.is_empty() => "none kept".into(),
                            (Some(k), _) => k.join(" + "),
                            (None, Some(f)) => f.clone(),
                            (None, None) => "--with".into(),
                        },
                        format!("{:?}", p.verdict).to_lowercase(),
                        format!(
                            "{} {:+.1}%",
                            p.objective.label(),
                            p.objective_delta_ratio * 100.0
                        ),
                        // The whole change is in `show PROVE`: a long one would pad every
                        // row of the table to its width.
                        clip_change(&p.change, CHANGE_WIDTH),
                    ]
                })
                .collect();
            o += &crate::report::style::table(
                &["prove", "run", "finding", "verdict", "objective", "change"],
                &rows,
                0,
            );
        }
        if self.hidden_trials_count > 0 {
            o += &dim(&format!(
                "{} prove trials hidden (--all lists them)\n",
                self.hidden_trials_count
            ));
        }
        if self.total_count as usize > self.runs.len() {
            o += &dim(&format!(
                "{} of {} runs (-n/--limit)\n",
                self.runs.len(),
                self.total_count
            ));
        }
        if self.proves_total_count as usize > self.proves.len() {
            o += &dim(&format!(
                "{} of {} proves (-n/--limit)\n",
                self.proves.len(),
                self.proves_total_count
            ));
        }
        o += &dim("show one: oprobe show RUN  (id, prefix, last, last~1)\n");
        o
    }
}

/// The widest a prove's change prints in the list.
const CHANGE_WIDTH: usize = 48;

/// A change (`PATH=VALUE` pairs) in `width` characters: the paths lose their leading parts
/// first (`…concurrent_limit.http=1`), the values never (11.1 U15: the sized value was the part
/// cut); only a change too long even then is cut at its end.
fn clip_change(change: &[String], width: usize) -> String {
    let whole = change.join(" ");
    if whole.chars().count() <= width {
        return whole;
    }
    // Each pair keeps its value and as many trailing path segments as fit, evenly.
    let shown = |keep: &[usize]| -> String {
        change
            .iter()
            .zip(keep)
            .map(|(c, &k)| match c.split_once('=') {
                Some((path, value)) => {
                    let segs: Vec<&str> = path.split('.').collect();
                    if k >= segs.len() {
                        c.clone()
                    } else {
                        format!("…{}={value}", segs[segs.len() - k..].join("."))
                    }
                }
                None => c.clone(),
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut keep: Vec<usize> = change
        .iter()
        .map(|c| c.split_once('=').map_or(1, |(p, _)| p.split('.').count()))
        .collect();
    loop {
        let s = shown(&keep);
        if s.chars().count() <= width {
            return s;
        }
        // Drop a leading segment from the pair that keeps the most.
        match keep.iter_mut().filter(|k| **k > 1).max_by_key(|k| **k) {
            Some(k) => *k -= 1,
            None => return clip(&s, width),
        }
    }
}

/// `s`, cut to `width` characters with an ellipsis when it is longer.
fn clip(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// `3m ago`, `5h ago`, `2d ago` from a run id's timestamp.
fn when(id: &str, now: std::time::SystemTime) -> String {
    let Some(t) = crate::model::RunId::parse(id).and_then(|r| r.started_at()) else {
        return "?".into();
    };
    let s = now.duration_since(t).map(|d| d.as_secs()).unwrap_or(0);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", s / 60),
        3600..86_400 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86_400),
    }
}

impl RunList {
    /// Keep the newest `n` runs and the newest `n` proves (`total_count` and
    /// `proves_total_count` stay the numbers stored).
    pub fn truncate(mut self, n: usize) -> Self {
        self.runs.truncate(n);
        self.proves.truncate(n);
        self
    }
}

/// The stored runs, newest first: the runs you made (and, with `all`, prove trials too),
/// and the proves.
pub(crate) fn list(app: &App, all: bool) -> Result<RunList> {
    let store = app.store();
    let every = store.list()?;
    let trials = every.iter().filter(|r| r.parent_id.is_some()).count() as u64;
    let mut runs: Vec<RunSummary> = every
        .into_iter()
        .filter(|r| all || r.parent_id.is_none())
        .collect();
    let proves: Vec<ProveSummary> = store
        .proves()?
        .into_iter()
        .filter_map(|v| {
            Some(ProveSummary {
                prove_id: v["prove_id"].as_str()?.to_owned(),
                run_id: v["run_id"].as_str()?.to_owned(),
                finding: v["finding"].as_str().map(str::to_owned),
                kept: v["steps"].as_array().filter(|s| !s.is_empty()).map(|s| {
                    s.iter()
                        .filter(|s| s["outcome"] == "kept")
                        .filter_map(|s| s["finding"].as_str().map(str::to_owned))
                        .collect()
                }),
                objective: serde_json::from_value(v["objective"].clone()).ok()?,
                verdict: serde_json::from_value(v["verdict"].clone()).ok()?,
                objective_delta_ratio: v["objective_delta"]["estimate"].as_f64().unwrap_or(0.0),
                change: serde_json::from_value(v["change"].clone()).unwrap_or_default(),
            })
        })
        .collect();
    // Each run's case (10.0 P4): proves are newest first, so the first of a run is its newest.
    // The newest prove of each run, found once (10.x searched every prove for every run).
    let mut newest: std::collections::HashMap<&str, _> = std::collections::HashMap::new();
    for p in &proves {
        newest.entry(p.run_id.as_str()).or_insert(p.verdict);
    }
    for r in &mut runs {
        let verdict = newest.get(r.id.as_str()).copied();
        r.case = super::case::state(r.remedies_count, verdict, &store.case(&r.id));
    }
    Ok(RunList {
        total_count: runs.len() as u64,
        hidden_trials_count: if all { 0 } else { trials },
        runs,
        proves_total_count: proves.len() as u64,
        proves,
    })
}

/// A shown run (`oprobe show`): the full report, where it is stored, and its rows for the
/// renderers.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Profile {
    pub path: String,
    #[serde(flatten)]
    pub run: RunReportOnly,
    /// The full run with its trace rows (not serialized; renderers use it).
    #[serde(skip)]
    #[schemars(skip)]
    pub full: Option<Box<Run>>,
    /// `--detail` (text output).
    #[serde(skip)]
    #[schemars(skip)]
    pub detail: bool,
    /// `--by`: the request rows grouped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<ByTable>,
    /// `--since/--until`: the numbers of that time range, recomputed from the trace rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<crate::report::range::RangeView>,
    /// Where the time of each interval and latency band went, what more in flight and larger
    /// requests buy, the connections, what each layer did, the waste and the headroom, from
    /// the trace rows of the run or of its range (absent without rows).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub insight: Option<crate::report::insight::Insight>,
    /// The run's case (10.0 P4): found, proved, saved, verified, observed in production.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub case: Option<super::Case>,
    /// The run used an operator a stored prove proved, on its baseline's workload: where it
    /// landed against the proof (as `run` said when it ran).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified: Option<Verification>,
    /// The case's next step once it is proved (11.1 U13: the verifying run, not the same
    /// prove again), or verified (the two runs compared); not serialized: it is `next`.
    #[serde(skip)]
    #[schemars(skip)]
    pub case_next: Option<crate::output::NextStep>,
}

/// `show --by`: the request rows grouped (and, by stage, the per-stage latency per API).
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct ByTable {
    pub by: crate::analysis::slice::By,
    pub groups: Vec<crate::analysis::slice::GroupRow>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<crate::analysis::slice::StageRow>,
}

impl ByTable {
    fn of(run: &Run, by: crate::analysis::slice::By, range: Option<(f64, f64)>) -> Self {
        use crate::analysis::slice;
        let inside = |t: i64| match range {
            Some((a, b)) => t >= (a * 1e6) as i64 && t < (b * 1e6) as i64,
            None => true,
        };
        let reqs: Vec<&crate::model::ReqRow> =
            run.reqs.iter().filter(|q| inside(q.t_us())).collect();
        let weights = run.op_weights();
        let mut groups = if by == slice::By::Label {
            slice::group_by_label(&reqs, &run.ops, &weights)
        } else {
            slice::group_weighted(&reqs, by, &weights)
        };
        if by == slice::By::Stage {
            let ops: Vec<&crate::model::OpRow> =
                run.ops.iter().filter(|o| inside(o.t_us())).collect();
            slice::with_backoff(&mut groups, &reqs, &ops, &weights);
        }
        Self {
            by,
            groups,
            stages: if by == slice::By::Stage {
                slice::stage_table_weighted(&reqs, &weights)
            } else {
                Vec::new()
            },
        }
    }

    fn text(&self) -> String {
        let rows: Vec<Vec<String>> = self
            .groups
            .iter()
            .map(|g| {
                // The backoff is no request's: it has no counts to show.
                let count = |n: u64| {
                    if g.key == crate::analysis::slice::BACKOFF_STAGE {
                        "-".to_owned()
                    } else {
                        n.to_string()
                    }
                };
                vec![
                    g.key.clone(),
                    count(g.requests_count),
                    format!("{:.1}%", g.time_ratio * 100.0),
                    fmt_ms(g.p50_ms),
                    fmt_ms(g.p99_ms),
                    count(g.errors_count),
                    count(g.throttled_count),
                    count(g.cold_count),
                ]
            })
            .collect();
        let mut o = crate::report::style::table(
            &[
                self.by.label(),
                "requests",
                "time",
                "p50",
                "p99",
                "errors",
                "throttled",
                "cold",
            ],
            &rows,
            0,
        );
        if !self.stages.is_empty() {
            let q = |s: &crate::analysis::slice::StageQ| {
                format!("{}/{}", fmt_ms(s.p50_ms), fmt_ms(s.p99_ms))
            };
            let rows: Vec<Vec<String>> = self
                .stages
                .iter()
                .map(|s| {
                    vec![
                        s.api.clone(),
                        s.requests_count.to_string(),
                        q(&s.queue),
                        q(&s.connect),
                        q(&s.send),
                        q(&s.ttfb),
                        q(&s.body),
                        q(&s.total),
                    ]
                })
                .collect();
            o += "\n";
            o += &crate::report::style::table(
                &[
                    "api", "requests", "queue", "connect", "send", "ttfb", "body", "total",
                ],
                &rows,
                0,
            );
            o += &dim("stage columns: p50/p99\n");
            // What the requests recorded beyond their stages: HTTP/2 open streams, the kernel's
            // upload timing, the CDN cache and the region.
            if self.stages.iter().any(|s| s.has_signals()) {
                let opt = |s: &Option<crate::analysis::slice::StageQ>| {
                    s.as_ref().map_or("-".to_owned(), q)
                };
                let counts = |m: &std::collections::BTreeMap<String, u64>| {
                    if m.is_empty() {
                        "-".to_owned()
                    } else {
                        m.iter()
                            .map(|(k, n)| format!("{k}×{n}"))
                            .collect::<Vec<_>>()
                            .join(" ")
                    }
                };
                let rows: Vec<Vec<String>> = self
                    .stages
                    .iter()
                    .map(|s| {
                        vec![
                            s.api.clone(),
                            s.streams_max_count
                                .map_or("-".to_owned(), |n| n.to_string()),
                            opt(&s.send_buffered),
                            opt(&s.upload_acked),
                            counts(&s.cache_status_count),
                            counts(&s.region_count),
                        ]
                    })
                    .collect();
                o += "\n";
                o += &crate::report::style::table(
                    &[
                        "api",
                        "streams",
                        "send buffered",
                        "upload acked",
                        "cache",
                        "region",
                    ],
                    &rows,
                    0,
                );
                o += &dim("request signals: p50/p99 over the requests that had them\n");
            }
        }
        o
    }
}

/// The report of a shown run.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct RunReportOnly {
    pub report: crate::model::Report,
    pub ops_count: u64,
    pub requests_count: u64,
}

impl CommandOutput for Profile {
    fn next(&self) -> Vec<crate::output::NextStep> {
        let mut v = crate::app::next::after_run(&self.run.report);
        if let Some(step) = &self.case_next {
            v.insert(0, step.clone());
        }
        // A verified run ends the loop, as `run` said (11.1 U2).
        if self.verified.as_ref().is_some_and(|x| x.held.confirmed()) {
            v.retain(|n| !n.cli.starts_with("oprobe prove"));
        }
        v
    }

    fn text(&self) -> String {
        if let Some(b) = &self.by {
            let mut o = String::new();
            if let Some(v) = &self.range {
                o += &dim(&format!(
                    "{} of the {:.1} s window · {} ops · {} requests\n",
                    crate::report::terminal::range_span(v.since_s, v.until_s),
                    self.run.report.run.window_s,
                    v.ops_count,
                    v.requests_count
                ));
            }
            o += &b.text();
            return o;
        }
        if let (Some(v), Some(run)) = (&self.range, &self.full) {
            return terminal::range_section_with(run, v, self.detail);
        }
        let mut o = match &self.full {
            Some(run) => terminal::render_run_with(run, self.detail),
            None => terminal::render(&self.run.report),
        };
        // Where the run is: the file to hand a teammate.
        if !self.path.is_empty() {
            if !o.ends_with('\n') {
                o.push('\n');
            }
            o += &dim(&format!("file: {}\n", self.path));
        }
        if let Some(c) = &self.case {
            o += &dim(&format!("case: {}\n", c.line()));
        }
        if let Some(v) = &self.verified {
            let line = v.line();
            o += &format!(
                "{}\n",
                if v.held.confirmed() {
                    crate::report::style::green(&line)
                } else {
                    crate::report::style::yellow(&line)
                }
            );
        }
        o
    }
}

impl Profile {
    /// Render every section (`--detail`).
    pub fn with_detail(mut self, detail: bool) -> Self {
        self.detail = detail;
        self
    }

    /// Group the request rows (`--by`). Refused, like `--since`, on a run without request
    /// rows (a report `.json`, a trace saved without its rows): there is nothing to group.
    pub fn with_by(mut self, by: Option<crate::analysis::slice::By>) -> Result<Self> {
        let Some(b) = by else {
            self.by = None;
            return Ok(self);
        };
        let Some(run) = self
            .full
            .as_deref()
            .filter(|r| !r.reqs.is_empty() && kept_rows(r))
        else {
            return Err(OprobeError::new(
                ErrorCode::UsageInvalidArgument,
                format!("this run has no request rows to group by {}", b.label()),
            )
            .with_hint(no_rows_hint(&self.run.report, "--by"))
            .into());
        };
        if b == crate::analysis::slice::By::Label && run.ops.iter().all(|o| o.label().is_none()) {
            return Err(OprobeError::new(
                ErrorCode::UsageInvalidArgument,
                "no operation in this file carries a label",
            )
            .with_hint("wrap the application's work in `oprobe_trace::label(\"NAME\", FUTURE)` and save the next trace")
            .into());
        }
        let range = self.range.as_ref().map(|v| (v.since_s, v.until_s));
        self.by = Some(ByTable::of(run, b, range));
        Ok(self)
    }

    /// Only the time range `[since, until)` (seconds into the window; `until` defaults to the
    /// window's end): its numbers, requests by API, verbs and slowest operations from the
    /// trace rows (`--since/--until`). Nothing changes when neither is given.
    pub fn with_range(mut self, since: Option<f64>, until: Option<f64>) -> Result<Self> {
        if since.is_none() && until.is_none() {
            return Ok(self);
        }
        let window = self.run.report.run.window_s;
        let (a, b) = (since.unwrap_or(0.0), until.unwrap_or(window));
        // `--since` past the window first: with no `--until` given, the end defaults to the
        // window's, and blaming an `--until` nobody passed confuses (K12).
        if a >= window {
            return Err(OprobeError::new(
                ErrorCode::UsageInvalidArgument,
                format!("--since ({a} s) is past the end of the {window:.1} s measurement window"),
            )
            .with_hint(format!(
                "pass a --since under {window:.1}s (seconds into the window)"
            ))
            .into());
        }
        if b <= a {
            return Err(OprobeError::new(
                ErrorCode::UsageInvalidArgument,
                format!("--until ({b} s) is not after --since ({a} s)"),
            )
            .with_hint("pass a range inside the window, e.g. --since 2s --until 6s")
            .into());
        }
        let Some(run) = self
            .full
            .as_deref()
            .filter(|r| !r.ops.is_empty() && kept_rows(r))
        else {
            return Err(OprobeError::new(
                ErrorCode::UsageInvalidArgument,
                "this run has no trace rows to recompute a time range from",
            )
            .with_hint(no_rows_hint(&self.run.report, "--since/--until"))
            .into());
        };
        self.insight = crate::report::insight::Insight::of(run, Some((a, b)));
        self.range = Some(crate::report::range::RangeView::of(run, a, b));
        Ok(self)
    }
}

/// Whether `run` kept rows a range or a grouping can stand on. A trace saved without its rows
/// holds only the slowest operations rebuilt from its aggregates: their numbers would be those
/// of a handful of slow operations, not of the traffic.
fn kept_rows(run: &Run) -> bool {
    let s = &run.report.sampling;
    !(s.kept_ops_count == 0 && (s.seen_ops_count > 0 || run.report.run.sampled))
}

/// The hint of a refused `flag` on a run without rows.
fn no_rows_hint(r: &crate::model::Report, flag: &str) -> String {
    if r.is_trace() {
        format!(
            "the trace holds aggregates only: show it without {flag}, or save the next one with `Handle::save` (it keeps the rows)"
        )
    } else {
        format!("show the whole run without {flag}")
    }
}

/// A prove result as `oprobe show PROVE_ID` prints it: the stored result, rendered as `prove`
/// rendered it (JSON: the prove schema). Showing it is not a gate: exit 0.
#[derive(Clone, Debug, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct ShownProve(pub super::prove::ProveOutput);

impl CommandOutput for ShownProve {
    fn text(&self) -> String {
        self.0.render(true)
    }
    fn next(&self) -> Vec<crate::output::NextStep> {
        self.0.next()
    }
}

/// The stored prove `r` names (its id, prefix, `last-prove` or `.prove.json` path), or `None`
/// when `r` names no prove. A prove whose run or trials were removed still shows: its result
/// is stored whole.
pub(crate) fn show_prove(app: &App, r: &RunRef) -> Result<Option<ShownProve>> {
    let Some(path) = app.store().resolve_prove(&r.0)? else {
        return Ok(None);
    };
    let raw = std::fs::read(&path)?;
    let out = super::prove::ProveOutput::from_json_slice(&raw).map_err(|e| {
        OprobeError::new(
            ErrorCode::UsageInvalidArgument,
            format!("prove result `{}` cannot be read: {e}", path.display()),
        )
        .with_hint(unreadable_prove_hint(app, &path))
    })?;
    Ok(Some(ShownProve(out)))
}

/// How to get rid of the unreadable prove result at `path`: `show --rm ID` only for a stored
/// prove named by its full id (a shorter stem or a file outside the store could prefix-match a
/// stored run, which `--rm` would delete instead); otherwise delete the file.
fn unreadable_prove_hint(app: &App, path: &std::path::Path) -> String {
    let id = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_suffix(".prove.json"))
        .filter(|id| crate::model::RunId::parse(id).is_some());
    let in_store = path
        .parent()
        .and_then(|d| std::fs::canonicalize(d).ok())
        .zip(std::fs::canonicalize(app.store().dir()).ok())
        .is_some_and(|(a, b)| a == b);
    match id {
        Some(id) if in_store => format!("remove it with `oprobe show --rm {id}`"),
        _ => format!("delete the file `{}`", path.display()),
    }
}

/// Result of `oprobe show A B [...]`: two or more stored runs or `.oprobe` files compared
/// side by side (JSON: the `run` schema, [`super::run::RunSet`]).
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Comparison {
    #[serde(flatten)]
    pub set: super::run::RunSet,
    #[serde(skip)]
    #[schemars(skip)]
    pub detail: bool,
}

impl CommandOutput for Comparison {
    fn next(&self) -> Vec<crate::output::NextStep> {
        self.set.runs.first().map_or_else(
            || vec![crate::app::next::list_runs()],
            |r| vec![crate::app::next::show(r.report.show_ref())],
        )
    }

    fn text(&self) -> String {
        let Some(cmp) = &self.set.comparison else {
            return self.set.text();
        };
        // A trace has no workload to be the same as (9.11 B1: every comparison with one said so).
        let same_workload = !self.set.runs.iter().any(|r| r.report.is_trace())
            && cmp.differences.iter().all(|d| !d.contains("workload"));
        let mut o = format!(
            "{} {} runs{}\n",
            bold("compare"),
            cmp.rows.len(),
            if same_workload {
                " · the same workload"
            } else {
                ""
            }
        );
        let rows: Vec<Vec<String>> = cmp
            .rows
            .iter()
            .map(|r| {
                vec![
                    r.run_id.clone(),
                    r.operator.clone(),
                    format!("{:.1}", r.goodput_ops_per_s),
                    fmt_ms(r.p50_ms),
                    fmt_ms(r.p99_ms),
                    format!("{:.2}%", r.throttled_request_ratio * 100.0),
                    r.failed_ops_count.to_string(),
                    r.top_finding.clone().unwrap_or_else(|| "—".into()),
                ]
            })
            .collect();
        o += &crate::report::style::table(
            &[
                "run",
                "operator",
                "ops/s",
                "p50",
                "p99",
                "throttled",
                "errors",
                "top finding",
            ],
            &rows,
            2,
        );
        if self.detail && !cmp.apis.is_empty() {
            let mut headers = vec!["api".to_owned()];
            for r in &cmp.rows {
                headers.push(format!("{} reqs / ttfb p99", r.run_id));
            }
            let h_refs: Vec<&str> = headers.iter().map(String::as_str).collect();
            let api_rows: Vec<Vec<String>> = cmp
                .apis
                .iter()
                .map(|a| {
                    let mut row = vec![a.api.clone()];
                    for (c, p99) in a.requests_count.iter().zip(&a.ttfb_p99_ms) {
                        if *c == 0 {
                            row.push("—".into());
                        } else {
                            row.push(format!("{c} / {}", fmt_ms(*p99)));
                        }
                    }
                    row
                })
                .collect();
            o += "\n";
            o += &crate::report::style::table(&h_refs, &api_rows, 2);
        }
        for d in &cmp.differences {
            o += &format!("  {}\n", dim(d));
        }
        if let Some(c) = &cmp.change {
            use crate::analysis::change::ChangeVerdict;
            let line = c.line();
            o += &format!(
                "  {}\n",
                match c.verdict {
                    ChangeVerdict::Improved => crate::report::style::green(&line),
                    ChangeVerdict::Unchanged => line,
                    _ => crate::report::style::yellow(&line),
                }
            );
        }
        for r in &self.set.runs {
            if let Some(f) = r.report.findings.first() {
                let next = f.remedy.next.clone().unwrap_or_default();
                o += &format!(
                    "  {} {}: {} {}\n",
                    dim("·"),
                    r.report.show_ref(),
                    f.cause,
                    dim(&next)
                );
            }
        }
        o += &dim("  each run: oprobe show RUN --detail\n");
        o
    }
}

/// Side-by-side comparison of two or more stored runs or `.oprobe` files (`oprobe show A B`).
pub(crate) fn compare(app: &App, refs: &[RunRef], detail: bool) -> Result<Comparison> {
    let mut runs = Vec::with_capacity(refs.len());
    for r in refs {
        let path = app.store().resolve(&r.0)?;
        let run = crate::store::runs::load_path(&path)?;
        let mut o = super::run::RunOutput::new(run, Some(path.display().to_string()), None);
        if detail {
            o.with_detail();
        }
        runs.push(o);
    }
    let mut set = super::run::RunSet::new(runs);
    let reports: Vec<&crate::model::Report> = set.runs.iter().map(|r| &r.report).collect();
    let lines = expectations(app, &reports);
    let full: Vec<&Run> = set.runs.iter().filter_map(|r| r.full.as_deref()).collect();
    let change = production_change(app, &full);
    if let Some(cmp) = set.comparison.as_mut() {
        cmp.differences.extend(lines);
        cmp.change = change;
    }
    Ok(Comparison { set, detail })
}

/// Whether production got better between two traces ([`crate::analysis::change`]; `None` for
/// anything but two traces), recorded on the case whose proof stands on the earlier one: the
/// run that replayed it. A comparison that cannot tell records nothing.
pub(crate) fn production_change(
    app: &App,
    runs: &[&Run],
) -> Option<crate::analysis::change::ProductionChange> {
    let [a, b] = runs else { return None };
    if !a.report.is_trace() || !b.report.is_trace() {
        return None;
    }
    let mut change = crate::analysis::change::between(a, b);
    let (before, after) = if a.report.show_ref() == change.before {
        (a, b)
    } else {
        (b, a)
    };
    if let Err(e) = super::case::observed(app, &before.report, &after.report, &change) {
        change
            .reasons
            .push(format!("not recorded on its case: {e:#}"));
    }
    Some(change)
}

/// The proof behind a compared run (9.10, the loop's last step): for each run after the first
/// whose operator is the candidate a stored prove of the first run proved, what that prove
/// expected of its objective and what this run observed. The line is what tells whether the
/// proven gain held outside the trials.
pub(crate) fn expectations(app: &App, reports: &[&crate::model::Report]) -> Vec<String> {
    if reports.len() < 2 {
        return Vec::new();
    }
    // Every improved prove of a compared run, newest first; in whatever order the runs come
    // (9.11 B1: only the first run's were read, and `show NEW OLD` lost the line).
    let ids: Vec<&str> = reports.iter().map(|r| r.run.id.as_str()).collect();
    let proves: Vec<super::prove::ProveOutput> = app
        .store()
        .proves()
        .unwrap_or_default()
        .into_iter()
        .filter(|v| v["run_id"].as_str().is_some_and(|id| ids.contains(&id)))
        .filter_map(|v| serde_json::from_value(v).ok())
        .filter(|p: &super::prove::ProveOutput| p.verdict == super::prove::ProveVerdict::Improved)
        .collect();
    let mut out = Vec::new();
    for b in reports {
        let used = crate::model::spec::redact_operator(&b.spec.profile.operator);
        let candidate = |p: &&super::prove::ProveOutput| {
            p.run_id != b.run.id
                && crate::operator::diff::diff(&p.operator, &used)
                    .changes
                    .iter()
                    .all(|c| c.path == "url")
        };
        // The prove that saved the operator this run used, else the newest.
        let Some(p) = proves
            .iter()
            .filter(candidate)
            .find(|p| p.saved_to.is_some())
            .or_else(|| proves.iter().find(candidate))
        else {
            continue;
        };
        let Some(a) = reports.iter().find(|r| r.run.id == p.run_id) else {
            continue;
        };
        let Some(j) = judge_against(p, a, b) else {
            continue;
        };
        let d = &p.objective_delta;
        let held = match j.held {
            Held::Within => "within the proven interval".to_owned(),
            Held::Beyond => "beyond the proven interval".to_owned(),
            Held::Short => {
                "short of the proven interval: another load, or the gain did not hold here"
                    .to_owned()
            }
            Held::Unclear => j.unclear.unwrap_or_default(),
        };
        let pct = |v: f64| format!("{:+.1} %", v * 100.0);
        out.push(format!(
            "{}: prove {} expected {} {} [{}, {}]; this run observed {}{} ({held})",
            b.run.id,
            p.prove_id,
            p.objective.label(),
            pct(d.estimate),
            pct(d.low),
            pct(d.high),
            pct(j.observed),
            against_trials(j.trials),
        ));
    }
    out
}

/// Where a run of a proven operator landed against the proof's interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Held {
    /// Inside the proven interval: the proof holds here.
    Within,
    /// Better than the whole interval.
    Beyond,
    /// Short of the interval, by more than one run varies: another load, or the gain did not
    /// hold here.
    Short,
    /// This run cannot tell (13.0): the client itself stood still in it, or it fell short of
    /// the interval by no more than one run varies.
    Unclear,
}

impl Held {
    /// The run confirms the proof.
    pub fn confirmed(self) -> bool {
        matches!(self, Self::Within | Self::Beyond)
    }
}

/// `run`: this run used the operator a stored prove proved (improved or a trade-off), on the
/// same workload, so it is checked against the proof (10.0 P2.3: the loop has an end).
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Verification {
    pub prove_id: String,
    /// The prove's baseline run, which `observed_ratio` is relative to (but see
    /// `baseline_trials_count`).
    pub baseline_run_id: String,
    /// The client itself stood still in the baseline run: `observed_ratio` is relative to the
    /// geometric mean of this many baseline trials of the prove instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_trials_count: Option<u64>,
    pub objective: super::prove::ProveObjective,
    /// The proven change of the objective (as the prove's `objective_delta`).
    pub expected: crate::analysis::stats::Interval,
    /// This run's objective against the baseline run's: 0.1 is 10 % higher.
    pub observed_ratio: f64,
    pub held: Held,
    /// Short of the interval: how far from its nearer edge (a ratio, as `observed_ratio`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_by_ratio: Option<f64>,
    /// `held` is `unclear`: why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unclear_because: Option<String>,
    /// The proven change (`PATH=VALUE`), which this run's operator carries (not serialized).
    #[serde(skip)]
    #[schemars(skip)]
    pub change: Vec<String>,
}

impl Verification {
    /// One line: "verified: matches the proof …", or how far short it fell.
    pub fn line(&self) -> String {
        let pct = |v: f64| format!("{:+.1} %", v * 100.0);
        let d = &self.expected;
        let proof = format!(
            "prove {} expected {} {} [{}, {}] against run {}, and this run observed {}{}",
            self.prove_id,
            self.objective.label(),
            pct(d.estimate),
            pct(d.low),
            pct(d.high),
            self.baseline_run_id,
            pct(self.observed_ratio),
            against_trials(self.baseline_trials_count)
        );
        match self.held {
            Held::Within => format!("verified: matches the proof ({proof})"),
            Held::Beyond => format!("verified: better than the proof ({proof})"),
            Held::Short => format!(
                "short of the proof by {:.1} points ({proof}): another load, or the gain did not hold here",
                self.short_by_ratio.unwrap_or(0.0) * 100.0
            ),
            Held::Unclear => format!(
                "not verified yet: {} ({proof}): run it again",
                self.unclear_because
                    .as_deref()
                    .unwrap_or("this run cannot tell")
            ),
        }
    }
}

/// What an observed change is relative to when it is not the baseline run.
fn against_trials(count: Option<u64>) -> String {
    count.map_or_else(String::new, |n| {
        format!(
            " against the prove's {n} baseline trials (the client itself stood still in that run)"
        )
    })
}

/// Run `run` measured the workload of `base`, but for the warm-up a layer of its operator
/// forces (11.1 U1: a proven `tail_cut` is measured after 2 s, its baseline after 500 ms, and
/// "verified" never fired for the demo's own remedy). The warm-up is not measured.
fn same_workload(base: &crate::config::Profile, run: &crate::config::Profile) -> bool {
    let mut a = base.workload.clone();
    if let Some(need) = run.operator.layer_warmup()
        && a.warmup.get() < need
    {
        a.warmup = crate::util::HumanDuration(need);
    }
    a.compared() == run.workload.compared()
}

/// A run against the proof of its operator ([`judge_against`]).
struct Judged {
    observed: f64,
    held: Held,
    short_by: Option<f64>,
    unclear: Option<String>,
    /// Against this many baseline trials of the prove, not its baseline run.
    trials: Option<u64>,
}

/// Where run `b` of the operator prove `p` proved landed against the proof, from its baseline
/// run `a`: `None` when either has no objective to compare.
///
/// The proven interval is that of the mean of many pairs; one run against one run varies as one
/// pair does. So a run short of the interval is `Short` only past what the proof's own pairs
/// say one more pair can be (Student's prediction interval at 95 %), and `Unclear` between.
/// (12.0 called every run short of the interval short: an operator whose gain held was "not
/// holding" when its machine hiccupped.)
///
/// A baseline run whose client stood still is no baseline, and no later run would change that:
/// the prove measured the same operator again and again, so its baseline trials stand in.
fn judge_against(
    p: &super::prove::ProveOutput,
    a: &crate::model::Report,
    b: &crate::model::Report,
) -> Option<Judged> {
    use super::prove::ProveObjective;
    let (na, nb) = (
        crate::report::view::NumbersView::of(a),
        crate::report::view::NumbersView::of(b),
    );
    let (base, now) = match p.objective {
        ProveObjective::Goodput => (na.goodput_ops_per_s, nb.goodput_ops_per_s),
        ProveObjective::P99 => (na.p99_ms, nb.p99_ms),
        ProveObjective::UnitMean => {
            let mean = |r: &crate::model::Report| {
                Some(r.replay.as_ref()?.units.as_ref()?.replayed.mean_ms)
            };
            (mean(a)?, mean(b)?)
        }
        // As a trial's ([`ProveObjective::value`]).
        ProveObjective::Failures => {
            let failed = |r: &crate::model::Report| {
                let n = crate::analysis::findings::non_throttle_failures(r);
                (n as f64 + 0.5) / (r.summary.ops as f64 + 1.0)
            };
            (failed(a), failed(b))
        }
    };
    if base <= 0.0 || now <= 0.0 {
        return None;
    }
    let pairs = super::prove::ab_pairs(p.objective, &p.trials);
    let (base, trials) = if a.self_stats.stalled(a.run.window_s) && !pairs.is_empty() {
        let logs: f64 = pairs.iter().map(|x| x.baseline.ln()).sum();
        let n = pairs.len();
        ((logs / n as f64).exp(), Some(n as u64))
    } else {
        (base, None)
    };
    let observed = now / base - 1.0;
    let judged = |held, short_by, unclear| Judged {
        observed,
        held,
        short_by,
        unclear,
        trials,
    };
    if b.self_stats.stalled(b.run.window_s) {
        let why = format!(
            "the client itself stood still for {:.1} s of this run",
            b.self_stats.client_stalled_ms / 1000.0
        );
        return Some(judged(Held::Unclear, None, Some(why)));
    }
    // Faster and failing more is not what was proven.
    if let Some((then, now)) = fails_more(p, a, b) {
        let why = format!(
            "{:.2} % of this run's operations failed, {:.2} % of the proof's",
            now * 100.0,
            then * 100.0
        );
        return Some(judged(Held::Unclear, None, Some(why)));
    }
    let d = &p.objective_delta;
    let (lo, hi) = (d.low.min(d.high), d.low.max(d.high));
    // The proven direction: goodput up, p99 down (the estimate's sign).
    let up = d.estimate >= 0.0;
    if (lo..=hi).contains(&observed) {
        return Some(judged(Held::Within, None, None));
    }
    if (up && observed > hi) || (!up && observed < lo) {
        return Some(judged(Held::Beyond, None, None));
    }
    let short_by = (observed - if up { lo } else { hi }).abs();
    let ratios: Vec<f64> = pairs
        .iter()
        .map(|x| (x.candidate / x.baseline).ln())
        .collect();
    let log = |ratio: f64| (1.0 + ratio).max(1e-9).ln();
    let proven = (log(if up { lo } else { hi }) - log(d.estimate)).abs();
    let one_run = one_run_varies(&ratios, p.noise_floor_ratio, proven);
    let off = (log(observed) - log(d.estimate)).abs();
    if off <= one_run {
        let why = format!(
            "it is short of the proof by {:.1} points, within what one run varies by here",
            short_by * 100.0
        );
        return Some(judged(Held::Unclear, Some(short_by), Some(why)));
    }
    Some(judged(Held::Short, Some(short_by), None))
}

/// The share of operations that failed in the proof and in run `b` of its operator, when `b`
/// failed more beyond chance (throttling aside, as in a trial). A proof whose changed operator
/// failed no more than the current one measured one share with all its trials and its run `a`;
/// one that did (a trade-off) allows what its changed operator failed.
fn fails_more(
    p: &super::prove::ProveOutput,
    a: &crate::model::Report,
    b: &crate::model::Report,
) -> Option<(f64, f64)> {
    use super::prove::{TrialKind, failures, failures_rose};
    let of = |r: &crate::model::Report| {
        let failed = crate::analysis::findings::non_throttle_failures(r);
        (failed as f64, r.summary.ops as f64)
    };
    let arm = |kind| {
        let v: Vec<_> = (p.trials.iter())
            .filter(|t| t.kind == kind && t.pair.is_some())
            .collect();
        failures(&v)
    };
    let (base, cand) = (arm(TrialKind::Baseline), arm(TrialKind::Candidate));
    let proof = if failures_rose(base, cand).is_some() {
        cand
    } else {
        let run = of(a);
        (base.0 + cand.0 + run.0, base.1 + cand.1 + run.1)
    };
    failures_rose(proof, of(b))
}

/// How far one more run's log ratio can be from the proof's estimate, 95 times in 100, by the
/// spread of the proof's own pairs `v` (log ratios); 0 when it kept fewer than two.
///
/// The spread is at least the proof's noise `floor`, as it is in the proof's own interval: a
/// few pairs that happen to agree do not say that a p99 is known better than its rank allows.
/// And the estimate is known no better than the proof says: its interval reaches `proven` from
/// it. (That interval, of a sequential test, is wider than the pairs' spread alone makes it:
/// without it one run had less room than the mean of all the pairs, and a p99 66.5 % lower was
/// "short" of a proof of 66.7 to 77.5 %.)
fn one_run_varies(v: &[f64], floor: f64, proven: f64) -> f64 {
    let n = v.len() as f64;
    if v.len() < 2 {
        return 0.0;
    }
    let mean = v.iter().sum::<f64>() / n;
    let var = v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1.0);
    let run = crate::analysis::verdict::t975(n - 1.0) * var.sqrt().max(floor);
    run.hypot(proven.max(run / n.sqrt()))
}

/// The check of `b` against the newest stored prove (improved or a trade-off) whose proven
/// operator `b` used, on the workload of the prove's baseline run; `None` when there is none.
pub(crate) fn verification(app: &App, b: &crate::model::Report) -> Option<Verification> {
    use super::prove::{ProveOutput, ProveVerdict};
    let used = crate::model::spec::redact_operator(&b.spec.profile.operator);
    let store = app.store();
    let proves = store.proves().ok()?;
    for v in proves {
        let Ok(p) = serde_json::from_value::<ProveOutput>(v) else {
            continue;
        };
        if !matches!(p.verdict, ProveVerdict::Improved | ProveVerdict::TradeOff)
            || p.run_id == b.run.id
            || !crate::operator::diff::diff(&p.operator, &used)
                .changes
                .iter()
                .all(|c| c.path == "url")
        {
            continue;
        }
        let Ok(path) = store.resolve(&p.run_id) else {
            continue;
        };
        let Ok(a) = crate::store::runs::load_path(&path).map(|r| r.report) else {
            continue;
        };
        if !same_workload(&a.spec.profile, &b.spec.profile) {
            continue;
        }
        let Some(j) = judge_against(&p, &a, b) else {
            continue;
        };
        return Some(Verification {
            prove_id: p.prove_id.clone(),
            baseline_run_id: p.run_id.clone(),
            baseline_trials_count: j.trials,
            objective: p.objective,
            expected: p.objective_delta,
            observed_ratio: j.observed,
            held: j.held,
            short_by_ratio: j.short_by,
            unclear_because: j.unclear,
            change: p.change.clone(),
        });
    }
    None
}

/// The run `r` names, with its rows.
pub(crate) fn show(app: &App, r: &RunRef) -> Result<Profile> {
    let path = app.store().resolve(&r.0)?;
    let mut run = crate::store::runs::load_path(&path)?;
    let case = super::case::case(app, r).ok().flatten();
    let verified = verification(app, &run.report);
    if let Some(v) = &verified {
        settle_verified(&mut run.report, v);
    }
    let case_next = case
        .as_ref()
        .and_then(|c| settle_case(app, c, &mut run.report));
    // A verified run with nothing left to prove has no case of its own to open.
    let open = |r: &crate::model::Report| {
        r.findings.iter().any(|f| {
            f.remedy
                .next
                .as_deref()
                .is_some_and(|n| n.starts_with("oprobe prove"))
        })
    };
    let case = case.filter(|c| {
        c.state != super::CaseState::Found
            || verified.as_ref().is_none_or(|v| !v.held.confirmed())
            || open(&run.report)
    });
    Ok(Profile {
        path: path.display().to_string(),
        run: RunReportOnly {
            report: run.report.clone(),
            ops_count: run.ops.len() as u64,
            requests_count: run.reqs.len() as u64,
        },
        by: None,
        insight: kept_rows(&run)
            .then(|| crate::report::insight::Insight::of(&run, None))
            .flatten(),
        full: Some(Box::new(run)),
        detail: false,
        range: None,
        case,
        verified,
        case_next,
    })
}

/// The paths a finding's remedy changes (none when it is not a layer).
fn remedy_paths(f: &crate::model::Finding) -> Vec<&str> {
    f.remedy
        .path
        .iter()
        .chain(&f.remedy.with)
        .map(String::as_str)
        .collect()
}

/// A change of `change` makes the remedy path `path` (the path itself, a field of it, or the
/// layer it is a field of).
fn covers(change: &str, path: &str) -> bool {
    change == path
        || path
            .strip_prefix(change)
            .is_some_and(|rest| rest.starts_with('.'))
        || change
            .strip_prefix(path)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// 11.1 U2: a run that holds a proof runs its remedy, so a finding whose remedy the proven
/// change makes is not proved again (11.0 said `next: oprobe prove … errors` beside "verified:
/// matches the proof", for the change the run carried). Its remedy says it is applied, and
/// that what is left is the service's.
pub(crate) fn settle_verified(report: &mut crate::model::Report, v: &Verification) {
    if !v.held.confirmed() {
        return;
    }
    let changed: Vec<&str> = v
        .change
        .iter()
        .map(|c| c.split_once('=').map_or(c.as_str(), |(k, _)| k))
        .collect();
    for f in &mut report.findings {
        let paths = remedy_paths(f);
        if !paths.is_empty() && paths.iter().all(|p| changed.iter().any(|c| covers(c, p))) {
            f.remedy.next = None;
            f.remedy.text = format!(
                "applied in this run ({}): what is left is the service's",
                v.change.join(", ")
            );
        }
    }
}

/// 11.1 U13: the next step of a run whose case moved past its finding, and the proved
/// finding's own `next` with it. Proved or saved: the run of the changed (or saved) operator
/// on this workload, which verifies it (11.0 offered the same prove again). Verified: this
/// run beside the run that verified it. `None` for any other state.
fn settle_case(
    app: &App,
    c: &super::Case,
    report: &mut crate::model::Report,
) -> Option<crate::output::NextStep> {
    use super::CaseState;
    let prove_id = match c.state {
        CaseState::Proved | CaseState::Saved => c.prove_id.clone()?,
        CaseState::Verified | CaseState::Observed => c.record.verified.as_ref()?.prove_id.clone(),
        CaseState::Found | CaseState::NotHolding => return None,
    };
    let path = app.store().resolve_prove(&prove_id).ok()??;
    let prove = super::prove::ProveOutput::from_json_slice(&std::fs::read(path).ok()?).ok()?;
    let step = match c.state {
        CaseState::Proved | CaseState::Saved => prove
            .next()
            .into_iter()
            .next()
            .filter(|n| n.cli.starts_with("oprobe run"))?,
        // The loop's last step: the trace this run replayed, against one saved with the change
        // deployed.
        CaseState::Verified if report.spec.profile.workload.replay.is_some() => {
            super::next::deploy(report)?
        }
        _ => {
            let q = crate::model::spec::shell_quote;
            crate::output::NextStep::new(
                "this run beside the run that verified its proof",
                format!(
                    "oprobe show {} {}",
                    q(&c.run_id),
                    q(&c.record.verified.as_ref()?.run_id)
                ),
            )
        }
    };
    let proved = prove.findings();
    for f in &mut report.findings {
        if proved.contains(&f.code.as_str()) {
            f.remedy.next = Some(step.cli.clone());
        }
    }
    Some(step)
}

/// The report of the run `r` names, without its rows: a run file's report is read from its
/// own frame (a fraction of a millisecond where decoding the rows takes most of a second);
/// any other file is loaded whole.
pub(crate) fn show_report(app: &App, r: &RunRef) -> Result<crate::model::Report> {
    let path = app.store().resolve(&r.0)?;
    match crate::store::runfile::read_report_file(&path) {
        Ok(report) => Ok(report),
        Err(_) => Ok(crate::store::runs::load_path(&path)?.report),
    }
}

/// Result of `oprobe show --rm`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct RemovedRuns {
    /// The ids deleted: each run, and each prove followed by its trial runs (oldest first).
    pub removed: Vec<String>,
}

impl CommandOutput for RemovedRuns {
    fn next(&self) -> Vec<crate::output::NextStep> {
        vec![crate::app::next::list_runs()]
    }

    fn text(&self) -> String {
        if self.removed.is_empty() {
            return "nothing to remove\n".into();
        }
        self.removed
            .iter()
            .map(|id| format!("  removed {id}\n"))
            .collect()
    }
}

/// The ids of the stored runs (or proves) `refs` name (a file outside the store is refused).
pub(crate) fn stored_ids(app: &App, refs: &[RunRef]) -> Result<Vec<String>> {
    let store = app.store();
    let mut ids: Vec<String> = Vec::new();
    // A run named twice (`show --rm X X`, an id and `last`) is one run: once in the result.
    let push = |ids: &mut Vec<String>, id: String| {
        if !ids.contains(&id) {
            ids.push(id);
        }
    };
    for RunRef(r) in refs {
        if let Some(p) = store.resolve_prove(r)? {
            if p.parent() != Some(store.dir()) {
                return Err(OprobeError::new(
                    ErrorCode::SafetyRefused,
                    format!("`{r}` is not a stored prove; delete files yourself"),
                )
                .into());
            }
            if let Some(id) = p
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".prove.json"))
            {
                push(&mut ids, id.to_owned());
                continue;
            }
        }
        let p = store.resolve(r)?;
        if p.parent() != Some(store.dir()) {
            return Err(OprobeError::new(
                ErrorCode::SafetyRefused,
                format!("`{r}` is not a stored run; delete files yourself"),
            )
            .into());
        }
        let id = p
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        push(&mut ids, id);
    }
    Ok(ids)
}

/// Delete the stored runs `refs` name; returns their ids.
pub(crate) fn rm(app: &App, refs: &[RunRef]) -> Result<RemovedRuns> {
    let ids = stored_ids(app, refs)?;
    let store = app.store();
    let mut removed = Vec::with_capacity(ids.len());
    for id in ids {
        // A prove goes with its trial runs, which are listed after it (N7: 9.3.3 listed the
        // prove alone, and the JSON did not say what was deleted).
        let mut trials = store.children(&id)?;
        trials.sort();
        if store.delete_prove(&id)? {
            removed.push(id);
            for t in trials {
                if !removed.contains(&t) {
                    removed.push(t);
                }
            }
        } else {
            store.delete(&id)?;
            if !removed.contains(&id) {
                removed.push(id);
            }
        }
    }
    Ok(RemovedRuns { removed })
}

/// How long runs stay in the trash (`<data>/trash/`) before [`trash`] removes them for good.
pub(crate) const TRASH_KEEP: std::time::Duration = std::time::Duration::from_secs(7 * 86_400);

/// Runs moved to the trash by [`App::trash`]: their ids and the trash folder that holds their
/// files, which [`App::restore`] puts back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TrashedRuns {
    pub ids: Vec<String>,
    /// The folder under `<data>/trash/` that holds their files.
    pub folder: std::path::PathBuf,
}

/// Move the stored runs `refs` name (a prove with its trial runs) into a new folder of
/// `<data>/trash/`; folders older than [`TRASH_KEEP`] go for good.
pub(crate) fn trash(app: &App, refs: &[RunRef]) -> Result<TrashedRuns> {
    let ids = stored_ids(app, refs)?;
    let root = app.paths.data_dir.join("trash");
    empty_trash(&root, TRASH_KEEP);
    let folder = root.join(crate::model::RunId::new().to_string());
    app.store().move_to(&ids, &folder)?;
    Ok(TrashedRuns { ids, folder })
}

/// Put runs [`trash`] moved back into the store.
pub(crate) fn restore(app: &App, t: &TrashedRuns) -> Result<()> {
    let root = app.paths.data_dir.join("trash");
    // A folder `trash` made: directly under `<data>/trash/`, named by a run id, no `..`.
    let named = t
        .folder
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| crate::model::RunId::parse(n).is_some());
    let plain = t.folder.components().all(|c| {
        !matches!(
            c,
            std::path::Component::ParentDir | std::path::Component::CurDir
        )
    });
    if !named || !plain || t.folder.parent() != Some(root.as_path()) {
        return Err(OprobeError::new(
            ErrorCode::SafetyRefused,
            format!("`{}` is not a trash folder of oprobe", t.folder.display()),
        )
        .into());
    }
    app.store().restore_from(&t.folder)
}

/// Remove the trash folders under `root` older than `keep` (best effort).
fn empty_trash(root: &std::path::Path, keep: std::time::Duration) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    for e in rd.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > keep);
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 13.0: a prove whose few pairs happened to agree called a p99 88.6 % lower "short of the
    /// proof" of 90.3 %: one run was given less room than the p99's own noise floor, which the
    /// proof's interval does count.
    #[test]
    fn one_run_varies_by_at_least_the_proofs_noise_floor() {
        let agree = [-2.330, -2.334, -2.332, -2.331, -2.333, -2.332];
        // t(5) · 0.07 · √(1 + 1/6)
        let room = one_run_varies(&agree, 0.07, 0.0);
        assert!((room - 0.1944).abs() < 1e-3, "{room}");
        // Pairs that spread by more than the floor say it themselves.
        let apart = [-2.0, -2.6, -2.2, -2.5, -2.1, -2.4];
        let wide = one_run_varies(&apart, 0.07, 0.0);
        assert!(wide > room, "{wide}");
        assert_eq!(wide, one_run_varies(&apart, 0.0, 0.0));
        assert_eq!(one_run_varies(&[-2.3], 0.07, 0.2), 0.0);
        // The nightly of 16.0: a proof of -72.6 % [-77.5, -66.7], and a run 66.5 % lower. One
        // run varies by more than the proof's own interval, not less.
        let (proven, off) = (0.1967, 0.2012);
        assert!(off > room);
        let room = one_run_varies(&agree, 0.07, proven);
        assert!(off < room && room < 0.28, "{room}");
    }

    /// 18.3 A: a run that matches the proof's gain and fails more than its trials did is not
    /// "verified"; one that fails as the proof said it would, or by chance, is.
    #[test]
    fn a_run_that_fails_more_than_the_proof_is_not_verified() {
        use crate::app::prove::{ProveOutput, TrialKind};
        let report = |goodput: f64, failed: u64| {
            let mut r = crate::report::fixture::run().report;
            r.summary.ops = 4000;
            r.summary.failed_ops = failed;
            r.summary.ops_per_s = goodput;
            r.run.window_s = 4000.0 / goodput;
            r.resilience.error_classes = [("server_error".to_owned(), failed)].into();
            r
        };
        let proof = |cand_failed: f64| -> ProveOutput {
            let mut p = crate::app::prove::tests::proof();
            for t in &mut p.trials {
                t.ops_count = 2000;
                t.error_ratio = if t.kind == TrialKind::Candidate {
                    cand_failed
                } else {
                    0.0
                };
            }
            p
        };
        let held = |p: &ProveOutput, failed: u64| {
            judge_against(p, &report(100.0, 0), &report(130.0, failed)).expect("judged")
        };
        let j = held(&proof(0.0), 0);
        assert!(j.held.confirmed(), "{:?} {}", j.held, j.observed);
        assert!(held(&proof(0.0), 2).held.confirmed(), "chance");
        let j = held(&proof(0.0), 13);
        assert_eq!(j.held, Held::Unclear);
        let why = j.unclear.unwrap();
        assert!(
            why.contains("0.33 % of this run's operations failed, 0.00 %"),
            "{why}"
        );
        assert!(
            held(&proof(0.004), 13).held.confirmed(),
            "as the proof said"
        );
    }

    /// 11.1 U1: a run of a proven `tail_cut` is measured after the 2 s warm-up the layer
    /// forces, and its baseline after 500 ms: the workloads are the same but for that warm-up,
    /// so the run is checked against the proof. Any other difference still refuses it.
    #[test]
    fn the_warmup_a_layer_forces_does_not_make_another_workload() {
        let base = crate::config::Profile::from_url("lab://demo");
        assert_eq!(
            base.workload.warmup.get(),
            std::time::Duration::from_millis(500)
        );
        let mut run = base.clone();
        run.operator.set("layers.tail_cut", "on").unwrap();
        run.workload.warmup = crate::util::HumanDuration(crate::operator::TAIL_CUT_WARMUP);
        assert!(same_workload(&base, &run));
        // Without the layer, a longer warm-up is a workload of its own.
        let mut longer = base.clone();
        longer.workload.warmup = crate::util::HumanDuration(crate::operator::TAIL_CUT_WARMUP);
        assert!(!same_workload(&base, &longer));
        let mut other = run.clone();
        other.workload.concurrency += 1;
        assert!(!same_workload(&base, &other));
    }

    /// 15.0: the run a proof starts from replays on a URL, undeclared; the run that verifies it
    /// replays on the operator saved. Both replay the same workload.
    #[test]
    fn whether_the_operator_was_declared_does_not_make_another_workload() {
        let mut url = crate::config::Profile::from_url("lab://demo");
        url.workload.replay = Some(
            serde_json::from_value(serde_json::json!({
                "file": "/p.oprobe", "fingerprint": "crc32c:1", "window": "5s", "undeclared": true,
            }))
            .unwrap(),
        );
        let mut saved = url.clone();
        saved.workload.replay.as_mut().unwrap().undeclared = false;
        assert!(same_workload(&url, &saved));
        saved.workload.replay.as_mut().unwrap().fingerprint = "crc32c:2".into();
        assert!(!same_workload(&url, &saved));
    }

    /// 11.1 U12: no runs yet points at the demo alone (`memory://` has no wire, connection or
    /// stage to show), and a list that hides prove trials says so plainly; 11.1 U15: a long
    /// change is cut in its paths, never in its values.
    #[test]
    fn the_list_reads_plainly() {
        crate::report::style::set(false);
        let mut list = RunList {
            runs: Vec::new(),
            total_count: 0,
            hidden_trials_count: 0,
            proves: Vec::new(),
            proves_total_count: 0,
        };
        let empty = list.text();
        assert!(empty.contains("oprobe demo"), "{empty}");
        assert!(!empty.contains("memory://"), "{empty}");
        list.runs.push(RunSummary::from(
            &crate::store::runs::tests::sample_run("20261120-143005-a1b2", None).report,
        ));
        list.hidden_trials_count = 6;
        assert!(
            list.text()
                .contains("6 prove trials hidden (--all lists them)")
        );
        let change = [
            "layers.retry.jitter=on".to_owned(),
            "layers.concurrent_limit.http=1".to_owned(),
        ];
        let cut = clip_change(&change, CHANGE_WIDTH);
        assert!(cut.chars().count() <= CHANGE_WIDTH, "{cut}");
        assert!(
            cut.ends_with("http=1") && cut.contains("jitter=on"),
            "{cut}"
        );
        let short = ["read.gap=2MiB".to_owned()];
        assert_eq!(clip_change(&short, CHANGE_WIDTH), "read.gap=2MiB");
    }

    #[test]
    fn relative_times() {
        let id = "20261120-143005-a1b2";
        let t = crate::model::RunId::parse(id)
            .unwrap()
            .started_at()
            .unwrap();
        let s = std::time::Duration::from_secs;
        assert_eq!(when(id, t + s(5)), "just now");
        assert_eq!(when(id, t + s(600)), "10m ago");
        assert_eq!(when(id, t + s(3 * 86_400)), "3d ago");
    }

    /// N7: removing a prove lists its trial runs too (9.3.3 listed the prove alone).
    #[test]
    fn removing_a_prove_lists_its_trials() {
        let d = tempfile::tempdir().unwrap();
        let app = App::new(crate::store::Paths {
            config_file: d.path().join("config.toml"),
            data_dir: d.path().join("data"),
        });
        let store = app.store();
        let pid = "20261120-150000-ffff";
        let trials = ["20261120-150001-a1b2", "20261120-150002-c3d4"];
        for t in trials {
            let mut run = crate::store::runs::tests::sample_run(t, None);
            run.report.run.parent_id = Some(pid.to_owned());
            store.save(&run).unwrap();
        }
        std::fs::write(store.dir().join(format!("{pid}.prove.json")), b"{}").unwrap();
        let removed = rm(&app, &[RunRef::from(pid)]).unwrap();
        assert_eq!(removed.removed, [pid, trials[0], trials[1]]);
        assert!(app.list_all().unwrap().runs.is_empty());
    }

    /// `show --rm X X` failed on the second X (the run was gone by then): a run named twice,
    /// by its id or another way, is removed once.
    #[test]
    fn a_run_named_twice_is_removed_once() {
        let d = tempfile::tempdir().unwrap();
        let app = App::new(crate::store::Paths {
            config_file: d.path().join("config.toml"),
            data_dir: d.path().join("data"),
        });
        let (a, b) = ("20261120-143005-a1b2", "20261120-143006-c3d4");
        for id in [a, b] {
            app.store()
                .save(&crate::store::runs::tests::sample_run(id, None))
                .unwrap();
        }
        let twice = [
            RunRef::from(a),
            RunRef::from(a),
            RunRef::from("20261120-143005"),
        ];
        assert_eq!(app.run_ids(&twice).unwrap(), [a]);
        let removed = rm(&app, &twice).unwrap();
        assert_eq!(removed.removed, [a]);
        let left: Vec<String> = app.list().unwrap().runs.into_iter().map(|r| r.id).collect();
        assert_eq!(left, [b]);
        // The trash takes a run named twice once too.
        let t = app.trash(&[RunRef::from(b), RunRef::from("last")]).unwrap();
        assert_eq!(t.ids, [b]);
    }

    /// `show --list` padded every row of the proves table to the longest `change` (300
    /// columns for a change of a dozen values): a long change is cut in the list.
    #[test]
    fn a_long_change_does_not_widen_the_list() {
        crate::report::style::set(false);
        let prove = |id: &str, change: Vec<String>| ProveSummary {
            prove_id: id.into(),
            run_id: "20261120-143005-a1b2".into(),
            finding: Some("throttling".into()),
            kept: None,
            objective: crate::app::ProveObjective::Goodput,
            verdict: crate::app::ProveVerdict::Improved,
            objective_delta_ratio: 0.12,
            change,
        };
        let long: Vec<String> = (0..12)
            .map(|i| format!("options.some_long_option_{i}=a-rather-long-value-{i}"))
            .collect();
        let list = RunList {
            runs: vec![RunSummary::from(
                &crate::store::runs::tests::sample_run("20261120-143005-a1b2", None).report,
            )],
            total_count: 1,
            hidden_trials_count: 0,
            proves: vec![
                prove(
                    "20261120-150000-0001",
                    vec!["layers.retry.jitter=true".into()],
                ),
                prove("20261120-150100-0002", long),
            ],
            proves_total_count: 2,
        };
        let text = list.text();
        let widest = text.lines().map(|l| l.chars().count()).max().unwrap();
        assert!(widest <= 140, "{widest} columns:\n{text}");
        assert!(text.contains("layers.retry.jitter=true"), "{text}");
        // The paths are cut first (11.1 U15): the first value is whole.
        assert!(
            text.contains("…some_long_option_0=a-rather-long-value-0 "),
            "{text}"
        );
        assert_eq!(clip("short", 48), "short");
        assert_eq!(clip("中文中文中文", 4), "中文中…");
    }

    #[test]
    fn trashed_runs_come_back() {
        let d = tempfile::tempdir().unwrap();
        let app = App::new(crate::store::Paths {
            config_file: d.path().join("config.toml"),
            data_dir: d.path().join("data"),
        });
        let store = app.store();
        for id in ["20261120-143005-a1b2", "20261120-143006-c3d4"] {
            store
                .save(&crate::store::runs::tests::sample_run(id, None))
                .unwrap();
        }
        let t = app.trash(&[RunRef::from("20261120-143005-a1b2")]).unwrap();
        assert_eq!(t.ids, ["20261120-143005-a1b2"]);
        assert!(t.folder.starts_with(d.path().join("data/trash")));
        let left: Vec<String> = app.list().unwrap().runs.into_iter().map(|r| r.id).collect();
        assert_eq!(left, ["20261120-143006-c3d4"]);
        // Undo: back in the list, the trash folder gone.
        app.restore(&t).unwrap();
        assert_eq!(app.list().unwrap().runs.len(), 2);
        assert!(!t.folder.exists());
        // A folder outside the trash is refused; an unknown run is an error.
        let bad = TrashedRuns {
            ids: vec![],
            folder: d.path().join("elsewhere"),
        };
        assert!(app.restore(&bad).is_err());
        // `<data>/trash/..` is the data dir: never restored from (it would be removed).
        for folder in [
            d.path().join("data/trash/.."),
            d.path().join("data/trash/notarun"),
        ] {
            let sneaky = TrashedRuns {
                ids: vec![],
                folder,
            };
            assert!(app.restore(&sneaky).is_err(), "{:?}", sneaky.folder);
        }
        assert!(d.path().join("data").exists());
        assert!(app.trash(&[RunRef::from("20261120-000000-ffff")]).is_err());
        // A trash of several runs that fails part-way moves nothing.
        assert!(
            app.trash(&[
                RunRef::from("20261120-143005-a1b2"),
                RunRef::from("20261120-000000-ffff"),
            ])
            .is_err()
        );
        assert_eq!(app.list().unwrap().runs.len(), 2);
    }
}
