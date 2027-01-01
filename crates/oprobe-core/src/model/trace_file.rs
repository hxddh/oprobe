//! A production trace as a [`Run`]: the `oprobe.trace/11` file (or a 10.x `/10` one) an application writes with the
//! embedded `oprobe-trace` layer (`Handle::save`, `Snapshot::save`), built into a report by the
//! same builder as a run ([`super::build_run`]), and marked for what it is (design v6 §2: the
//! workbench opens it like any other profile).
//!
//! What differs from a run oprobe drove:
//! - `run.source` is `trace`; there is no workload (no preset, mix or dataset) and nothing to
//!   replay, so `oprobe prove` refuses it;
//! - the operator is what the layer saw: the service's scheme, name (bucket), root and HTTP
//!   client posture;
//! - every OpenDAL call is recorded as an operation linked to the requests it issued (keys
//!   hashed, design v7 B1), so the summary, verbs, hot keys, prefixes and over-read read them
//!   as a run's do;
//! - only the findings the trace can support are kept ([`TRACE_FINDINGS`], plus
//!   [`OP_TRACE_FINDINGS`] when it has operation rows). The ones that need a load oprobe varied
//!   or its own client (bandwidth cap, client bound) are not derived; the ones that judge the
//!   operator's `read.concurrent` / `write.concurrent` read what its requests did instead of
//!   oprobe's defaults.

use std::path::Path;
use std::time::{Duration, SystemTime};

use super::report::*;
use super::{Run, RunId};
use crate::trace::{ServiceRecord, Snapshot, TraceFile};

/// The findings a production trace keeps (they read request rows and aggregates only).
pub const TRACE_FINDINGS: &[&str] = &[
    "errors",
    "throttling",
    "rate_limit",
    "key_limit",
    "hung_requests",
    "tail_stragglers",
    "cold_connections",
    "serial_reads",
    "invalid_run",
];

/// The findings a trace with operation rows keeps besides [`TRACE_FINDINGS`]: they read
/// operations (ranges per read, parts per write, repeated keys).
pub const OP_TRACE_FINDINGS: &[&str] = &["small_ranges", "slow_multipart", "repeated_reads"];

/// The operator URL of the service a trace recorded (`s3://bucket/root`); `unknown://` when
/// the file does not say (a bare `Snapshot::save`).
pub(crate) fn operator_url(s: Option<&ServiceRecord>) -> String {
    let Some(s) = s else {
        return "unknown://".into();
    };
    let root = s.root.trim_matches('/');
    match s.scheme.as_str() {
        "memory" => "memory://".into(),
        "fs" => format!("fs:///{root}"),
        scheme => {
            let mut u = format!("{scheme}://{}", s.name);
            if !root.is_empty() {
                u.push('/');
                u.push_str(root);
            }
            u
        }
    }
}

fn is_non_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => {
            let o = ip.octets();
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        std::net::IpAddr::V6(ip) => {
            ip.is_loopback()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// The options that send a run where a trace's requests went (`endpoint`, from the first
/// request's URL), or none when that is the service's own endpoint (AWS for `s3`, Google for
/// `gcs`, Azure for `azblob`), which `oprobe run URL` finds by itself. A host that starts with
/// the bucket's name addressed it virtual-host style: the endpoint is the rest, with
/// `enable_virtual_host_style`.
pub(crate) fn service_endpoint(
    scheme: &str,
    bucket: &str,
    endpoint: &str,
) -> Vec<(&'static str, String)> {
    let Some((proto, rest)) = endpoint.split_once("://") else {
        return Vec::new();
    };
    let host = rest
        .split(['/', ':'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let own = |suffixes: &[&str]| suffixes.iter().any(|s| host == s[1..] || host.ends_with(s));
    let default = match scheme {
        "s3" => own(&[".amazonaws.com", ".amazonaws.com.cn"]),
        "gcs" => own(&[".googleapis.com"]),
        "azblob" | "azdls" | "azfile" => own(&[
            ".core.windows.net",
            ".core.chinacloudapi.cn",
            ".core.usgovcloudapi.net",
        ]),
        _ => false,
    };
    if default || host.is_empty() {
        return Vec::new();
    }
    // A host is case-insensitive (a kept transport records it as typed).
    let prefix = format!("{bucket}.");
    let without_bucket = rest
        .get(..prefix.len())
        .filter(|h| h.eq_ignore_ascii_case(&prefix))
        .map(|_| &rest[prefix.len()..]);
    match without_bucket {
        Some(rest) if scheme == "s3" && !bucket.is_empty() => vec![
            ("endpoint", format!("{proto}://{rest}")),
            ("enable_virtual_host_style", "true".into()),
        ],
        _ => vec![("endpoint", endpoint.to_owned())],
    }
}

/// The endpoint a trace's requests went to when it is not the service's default (K8): remotes
/// on loopback, private, link-local or CGNAT/Tailscale addresses (a lab, MinIO, a gateway), as
/// `http://ip:port` (`https` when the requests used TLS). `None` otherwise: a public address is
/// taken for the service's own endpoint, which `oprobe run URL` finds by itself.
pub(crate) fn custom_endpoint(r: &Report) -> Option<String> {
    if let Some(e) = r.spec.profile.operator.options.get("endpoint") {
        return Some(e.clone());
    }
    let addrs: Vec<std::net::SocketAddr> = r
        .network
        .remotes
        .iter()
        .filter_map(|x| x.remote.parse().ok())
        .collect();
    if addrs.is_empty() || !addrs.iter().all(|a| is_non_public_ip(a.ip())) {
        return None;
    }
    let a = addrs
        .iter()
        .copied()
        .find(|a| a.is_ipv4())
        .unwrap_or(addrs[0]);
    let tls = !r.network.tls.version.is_empty() || a.port() == 443;
    Some(format!("{}://{a}", if tls { "https" } else { "http" }))
}

/// The run to prove a remedy on, for a trace that did not record its workload: `oprobe run
/// OPERATOR` with [`workload_settings`] (`--preset`, `-c`, `--object-size`, `--objects` and the
/// other keys as `--set`). OPERATOR is the user's to name, as in [`replay_command`]: 18.2 named
/// the traced bucket and its endpoint, and a pasted command wrote its load to production.
pub(crate) fn run_command(r: &Report) -> String {
    let mut c = "oprobe run OPERATOR".to_owned();
    for (key, value) in workload_settings(r) {
        match key {
            "preset" => c += &format!(" --preset {value}"),
            "concurrency" => c += &format!(" -c {value}"),
            "object_size" => c += &format!(" --object-size {value}"),
            "objects" => c += &format!(" --objects {value}"),
            _ => {
                c += &format!(
                    " --set {}",
                    super::spec::shell_quote(&format!("{key}={value}"))
                )
            }
        }
    }
    c
}

/// What `OPERATOR` stands for in a command a trace suggests.
pub(crate) const TEST_OPERATOR: &str =
    "OPERATOR: a test bucket of the same service, not the one recorded (the run writes to it)";

/// The step after a trace: its workload on an operator for tests, to prove a remedy on.
pub(crate) fn next_step(r: &Report) -> crate::output::NextStep {
    let (what, command) = match r.recorded_workload {
        Some(_) => ("replay the recorded workload", replay_command(r.show_ref())),
        None => ("run a workload like the recorded one", run_command(r)),
    };
    crate::output::NextStep::new(
        format!("{what} on OPERATOR, a test bucket of the same service, then prove that run"),
        command,
    )
}

/// The service a trace recorded and the `--set` settings, in order, of the run that reproduces
/// its workload (9.9 L1): a workload *like* the trace's, from the existing workload keys, not a
/// replay (a trace has none to replay).
///
/// - `options.endpoint` when the requests went to a custom endpoint;
/// - then [`workload_settings`].
///
/// `None` when the file does not name the service.
pub(crate) fn reproduction(r: &Report) -> Option<(String, Vec<(&'static str, String)>)> {
    let url = &r.spec.operator_ref;
    if url.is_empty() || url.starts_with("unknown://") {
        return None;
    }
    let mut sets: Vec<(&'static str, String)> = Vec::new();
    if let Some(e) = custom_endpoint(r) {
        sets.push(("options.endpoint", e));
        if let Some(v) = r
            .spec
            .profile
            .operator
            .options
            .get("enable_virtual_host_style")
        {
            sets.push(("options.enable_virtual_host_style", v.clone()));
        }
    }
    sets.extend(workload_settings(r));
    Some((url.clone(), sets))
}

/// The settings of a workload like the one a trace recorded, on whatever operator:
/// - `preset` for the dataset's shape, when the operations match a non-default one;
/// - `concurrency`: the operations the application kept in flight;
/// - `object_size`: what it read or wrote whole;
/// - `mix`: its operations by count, a range read at the size it read and a write at the size
///   it wrote (9.4–9.8 kept only the preset's mix: a 90/10 read/write application ran 60/30/10,
///   and its range sizes were lost);
/// - `objects` and `access` (`hotset:F/P`), when a hot key was found (`key_limit`,
///   `repeated_reads`): the keys it read, and the share its hottest took.
fn workload_settings(r: &Report) -> Vec<(&'static str, String)> {
    let mut sets: Vec<(&'static str, String)> = Vec::new();
    let preset = inferred_preset(r);
    if let Some(preset) = preset {
        sets.push(("preset", preset.to_owned()));
    }
    if let Some(n) = observed_concurrency(r) {
        sets.push(("concurrency", n.to_string()));
    }
    let mix = observed_mix(r);
    // The largest range read: objects hold it, or the range reads a whole object (9.10 F6).
    let largest_range = mix
        .iter()
        .filter_map(|o| match o.op {
            crate::config::OpKind::Read { size: Some(s) } => Some(s.0),
            _ => None,
        })
        .max();
    if preset != Some("range-reads")
        && preset != Some("list-stat")
        && let Some(size) = observed_object_size(r)
    {
        let size = crate::util::ByteSize(size.0.max(largest_range.unwrap_or(0)));
        sets.push(("object_size", size.to_string()));
    } else if let (Some(p), Some(range)) = (preset, largest_range)
        && let Ok(p) = crate::config::Preset::parse(p)
        && range > p.defaults().0.object_size.0
    {
        // The preset's objects are smaller than the ranges read from them (9.11 A3).
        sets.push(("object_size", crate::util::ByteSize(range).to_string()));
    }
    if !mix.is_empty()
        && let Ok(json) = serde_json::to_string(&mix)
    {
        sets.push(("mix", json));
    }
    if let Some((objects, access)) = observed_hotset(r) {
        sets.push(("objects", objects.to_string()));
        sets.push(("access", access));
    }
    sets
}

/// The operations of a trace as a workload mix: each verb a workload can issue, weighted by its
/// share of the operations (in percent, at least 1); a range read at the size it read, a write
/// at the size it wrote.
fn observed_mix(r: &Report) -> Vec<crate::config::OpSpec> {
    use crate::config::{OpKind, OpSpec};
    let size = |bytes: f64| {
        let unit = if bytes >= (1u64 << 20) as f64 {
            1u64 << 20
        } else {
            1u64 << 10
        };
        crate::util::ByteSize(((bytes / unit as f64).round().max(1.0) as u64) * unit)
    };
    let kinds: Vec<(OpKind, u64)> = r
        .verbs
        .iter()
        .filter(|v| v.count > 0)
        .filter_map(|v| {
            let kind = match v.verb.as_str() {
                "read.full" | "read" => OpKind::Read { size: None },
                "read.range" => OpKind::Read {
                    size: Some(size(v.bytes_per_op)),
                },
                "write" => OpKind::Write {
                    size: size(v.bytes_per_op),
                },
                "write.multipart" => OpKind::MultipartWrite {
                    size: size(v.bytes_per_op),
                },
                "stat" => OpKind::Stat,
                "list" => OpKind::List { recursive: false },
                "copy" => OpKind::Copy,
                d if d.starts_with("delete") => OpKind::Delete { batch: 1 },
                _ => return None,
            };
            Some((kind, v.count))
        })
        .collect();
    let total: u64 = kinds.iter().map(|k| k.1).sum();
    if total == 0 {
        return Vec::new();
    }
    let mut mix: Vec<OpSpec> = Vec::new();
    for (op, count) in kinds {
        let weight = ((count as f64 * 100.0 / total as f64).round() as u32).max(1);
        match mix.iter_mut().find(|m| m.op == op) {
            Some(m) => m.weight += weight,
            None => mix.push(OpSpec { weight, op }),
        }
    }
    mix
}

/// The keys a trace read and its hot set as `hotset:F/P`, when a hot key was found (a
/// `key_limit` or `repeated_reads` finding): `F` the share of the keys at least twice as
/// popular as an even spread, `P` the share of the requests they took. The keys are the first
/// reads of a key (`cold`), at least 2 and at most 1 000. `None` without such a finding, or
/// when the keys are not skewed.
fn observed_hotset(r: &Report) -> Option<(u64, String)> {
    if !r
        .findings
        .iter()
        .any(|f| matches!(f.code.as_str(), "key_limit" | "repeated_reads"))
    {
        return None;
    }
    let keys = r
        .dimensions
        .cold_warm
        .iter()
        .find(|s| s.key == "cold")
        .map(|s| s.ops_count)?;
    if keys < 2 {
        return None;
    }
    let even = 1.0 / keys as f64;
    let hot: Vec<f64> = r
        .dimensions
        .hot_keys
        .iter()
        .map(|k| k.share_ratio)
        .filter(|s| *s >= 2.0 * even)
        .collect();
    let fraction = hot.len() as f64 / keys as f64;
    let probability: f64 = hot.iter().sum::<f64>().min(0.99);
    if hot.is_empty() || probability <= fraction * 1.5 {
        return None;
    }
    let objects = keys.clamp(2, 1_000);
    // At least one hot key of the objects the run generates.
    let fraction = fraction.max(1.0 / objects as f64);
    Some((objects, format!("hotset:{fraction:.3}/{probability:.2}")))
}

/// The operations the application kept in flight on average (Little's law: the rate of each
/// verb times its mean latency, summed), at least 1 and at most 1 024. `None` without
/// operations.
fn observed_concurrency(r: &Report) -> Option<u64> {
    let busy: f64 = r
        .verbs
        .iter()
        .map(|v| v.ops_per_s * v.latency.mean / 1000.0)
        .filter(|x| x.is_finite())
        .sum();
    (busy > 0.0).then(|| (busy.ceil() as u64).clamp(1, 1024))
}

/// The size of the objects the application read or wrote whole: the bytes per operation of
/// its most frequent whole read or write, rounded to a KiB (to a MiB from 1 MiB). `None` when
/// it moved no data that way.
fn observed_object_size(r: &Report) -> Option<crate::util::ByteSize> {
    let v = r
        .verbs
        .iter()
        .filter(|v| v.verb == "read.full" || v.verb.starts_with("write"))
        .filter(|v| v.bytes_per_op >= 1.0)
        .max_by_key(|v| v.count)?;
    let unit = if v.bytes_per_op >= (1u64 << 20) as f64 {
        1u64 << 20
    } else {
        1u64 << 10
    };
    let n = (v.bytes_per_op / unit as f64).round().max(1.0) as u64;
    Some(crate::util::ByteSize(n * unit))
}

fn inferred_preset(r: &Report) -> Option<&'static str> {
    let total: u64 = r.verbs.iter().map(|v| v.count).sum();
    if total == 0 {
        return None;
    }
    let writes: u64 = r
        .verbs
        .iter()
        .filter(|v| {
            v.verb.starts_with("write")
                || matches!(
                    v.verb.as_str(),
                    "PutObject" | "UploadPart" | "CreateMultipart"
                )
        })
        .map(|v| v.count)
        .sum();
    let meta: u64 = r
        .verbs
        .iter()
        .filter(|v| {
            matches!(
                v.verb.as_str(),
                "list" | "stat" | "ListObjectsV2" | "HeadObject"
            )
        })
        .map(|v| v.count)
        .sum();
    let ranges: u64 = r
        .verbs
        .iter()
        .filter(|v| v.verb == "read.range" || v.verb.contains("parquet"))
        .map(|v| v.count)
        .sum();
    let multipart = r
        .verbs
        .iter()
        .any(|v| v.verb.contains("multipart") || v.verb == "UploadPart")
        || r.apis
            .iter()
            .any(|a| a.api == crate::trace::Api::UploadPart && a.count > 0);
    let max_bpo = r
        .verbs
        .iter()
        .map(|v| v.bytes_per_op)
        .fold(0.0_f64, f64::max);
    if writes == 0 && meta.saturating_mul(10) >= total.saturating_mul(7) {
        Some("list-stat")
    } else if writes == 0 && ranges.saturating_mul(2) >= total {
        Some("range-reads")
    } else if multipart || max_bpo >= (4 << 20) as f64 {
        Some("large-objects")
    } else {
        None
    }
}

/// `2026-11-22T10:00:00Z` as a time.
pub(crate) fn parse_rfc3339(s: &str) -> Option<SystemTime> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<u32>().ok();
    crate::util::utc_time(
        n(0..4)? as i64,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    )
}

/// The run as the findings read a trace with operations: the operations it observed stand in
/// for the workload mix (by verb, weighted by count), so the findings that apply to reads or
/// writes know there were some. A view, never stored: the report's workload stays empty.
/// What an application that labels its work did outside any label: a task it spawned starts
/// without one, and is missing from every unit's numbers (18.5: 521 of 4 561 requests of a
/// query engine, which nothing said).
fn unlabelled(run: &Run) -> Option<String> {
    if run.units.is_empty() {
        return None;
    }
    let of = |label: bool| -> f64 {
        (run.ops.iter())
            .filter(|o| o.t_us() >= 0 && (!label || o.label().is_none()))
            .map(|o| o.weight())
            .sum()
    };
    let (all, out) = (of(false), of(true));
    (out >= MIN_UNLABELLED_RATIO * all && out > 0.0).then(|| {
        format!(
            "{} of {} operations ran outside any label, and are in no unit of work: a task the application spawns starts without one (wrap it in `oprobe_trace::same_label`)",
            out.round(),
            all.round()
        )
    })
}

/// The share of the operations outside any label that is worth a word.
const MIN_UNLABELLED_RATIO: f64 = 0.05;

fn observed_view(run: &Run) -> Run {
    let mut counts: std::collections::BTreeMap<&str, u64> = Default::default();
    for o in run.ops.iter().filter(|o| o.t_us() >= 0) {
        let op = if o.verb().starts_with("read") {
            "read"
        } else if o.verb().starts_with("write.multipart") {
            "multipart_write"
        } else if o.verb().starts_with("write") {
            "write"
        } else {
            continue;
        };
        *counts.entry(op).or_default() += 1;
    }
    let mut view = Run {
        report: run.report.clone(),
        ops: run.ops.clone(),
        reqs: run.reqs.clone(),
        units: Vec::new(),
    };
    view.report.workload.mix = counts
        .into_iter()
        .map(|(op, n)| MixEntry {
            weight: n.min(u64::from(u32::MAX)) as u32,
            op: op.to_owned(),
            ..Default::default()
        })
        .collect();
    view
}

/// Whether every operation issued its `api` requests one after another (no two overlapping in
/// time): what an operator with `concurrent = 1` does.
fn sequential(run: &Run, api: crate::trace::Api) -> bool {
    let mut by_op: std::collections::HashMap<u64, Vec<(i64, i64)>> = Default::default();
    for q in run.reqs.iter().filter(|q| q.op_id() != 0 && q.api() == api) {
        let start = q.t_us();
        by_op
            .entry(q.op_id())
            .or_default()
            .push((start, start.saturating_add(q.total_us() as i64)));
    }
    by_op.into_values().all(|mut v| {
        v.sort_unstable();
        v.windows(2).all(|w| w[1].0 >= w[0].1)
    })
}

/// The longest recording a trace may span (ten years): beyond it the file is corrupt.
const MAX_ELAPSED_S: f64 = 10.0 * 365.25 * 86_400.0;

/// The largest integer a trace aggregate may hold (2^53: exact as a float, and far beyond any
/// real count or byte total), so sums and conversions cannot overflow.
const MAX_COUNT: u64 = 1 << 53;

/// The largest float a trace aggregate may hold (rates, means, quantiles in ms).
const MAX_FLOAT: f64 = 1e15;

/// The largest time offset or duration of one row (µs): the longest recording.
const MAX_ROW_US: u64 = (MAX_ELAPSED_S * 1e6) as u64;

/// The most bytes one request or operation may move (1 PiB).
const MAX_ROW_BYTES: u64 = 1 << 50;

/// Check that every value of a trace file is in range: finite, non-negative where it must be,
/// and within sane bounds, so building the report cannot overflow or panic. The error names
/// the first value out of range.
pub(crate) fn validate(s: &Snapshot, rows: &crate::trace::TraceRows) -> Result<(), String> {
    if !(s.elapsed_s.is_finite() && (0.0..=MAX_ELAPSED_S).contains(&s.elapsed_s)) {
        return Err(format!(
            "snapshot.elapsed_s = {} is not a duration between 0 and {MAX_ELAPSED_S} s",
            s.elapsed_s
        ));
    }
    let doc = serde_json::to_value(s).map_err(|e| e.to_string())?;
    check_value("snapshot", &doc)?;
    for (i, r) in rows.reqs.iter().enumerate() {
        let us = [
            r.queue_us(),
            r.dns_us(),
            r.tcp_us(),
            r.proxy_us(),
            r.tls_us(),
            r.send_us(),
        ]
        .into_iter()
        .chain([r.ttfb_us(), r.body_us(), r.stall_us(), r.total_us()]);
        if r.t_us().unsigned_abs() > MAX_ROW_US || us.into_iter().any(|v| v > MAX_ROW_US) {
            return Err(format!("rows.reqs[{i}]: a time is out of range"));
        }
        if r.bytes_up() > MAX_ROW_BYTES || r.bytes_down() > MAX_ROW_BYTES {
            return Err(format!("rows.reqs[{i}]: a byte count is out of range"));
        }
        if r.retry_after_ms().is_some_and(|v| v > MAX_ROW_US / 1000) {
            return Err(format!("rows.reqs[{i}].retry_after_ms is out of range"));
        }
    }
    for (i, u) in rows.units.iter().enumerate() {
        if u.t_us > MAX_ROW_US || u.latency_us > MAX_ROW_US {
            return Err(format!("rows.units[{i}]: a time is out of range"));
        }
    }
    for (i, o) in rows.ops.iter().enumerate() {
        let b = o.breakdown();
        let us = [
            b.queue_us,
            b.cache_us,
            b.backend_us,
            b.retry_us,
            b.client_us,
        ];
        if o.t_us().unsigned_abs() > MAX_ROW_US
            || o.latency_us() > MAX_ROW_US
            || us.into_iter().any(|v| v > MAX_ROW_US)
        {
            return Err(format!("rows.ops[{i}]: a time is out of range"));
        }
        if o.bytes() > MAX_ROW_BYTES {
            return Err(format!("rows.ops[{i}].bytes is out of range"));
        }
    }
    Ok(())
}

/// Every number of an aggregate in range; the quantiles of a latency non-negative.
fn check_value(at: &str, v: &serde_json::Value) -> Result<(), String> {
    use serde_json::Value;
    match v {
        Value::Number(n) => {
            let ok = if let Some(u) = n.as_u64() {
                u <= MAX_COUNT
            } else if let Some(i) = n.as_i64() {
                i.unsigned_abs() <= MAX_COUNT
            } else {
                n.as_f64()
                    .is_some_and(|f| f.is_finite() && f.abs() <= MAX_FLOAT)
            };
            if !ok {
                return Err(format!("{at} = {n} is out of range"));
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                check_value(&format!("{at}[{i}]"), x)?;
            }
        }
        Value::Object(o) => {
            let quantiles = o.contains_key("p50_ms") && o.contains_key("p99_ms");
            for (k, x) in o {
                let at = format!("{at}.{k}");
                if quantiles && x.as_f64().is_some_and(|f| f < 0.0) {
                    return Err(format!("{at} = {x} is negative"));
                }
                check_value(&at, x)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Build the run of a trace file `path` (already read). Fails, as a usage error, on a file
/// whose values are out of range ([`validate`]).
pub(crate) fn trace_run(
    mut file: TraceFile,
    path: &Path,
) -> Result<Run, crate::errors::OprobeError> {
    let has_rows = file.has_rows();
    let mut rows = file.take_rows();
    let workload = file.workload.take();
    let valid = validate(&file.snapshot, &rows)
        .and_then(|()| workload.as_ref().map_or(Ok(()), crate::replay::validate));
    valid.map_err(|why| {
        crate::errors::OprobeError::new(
            crate::errors::ErrorCode::UsageInvalidArgument,
            format!("trace file `{}` is corrupt: {why}", path.display()),
        )
        .with_hint("save the profile again with oprobe-trace's `Handle::save`")
    })?;
    let has_ops = !rows.ops.is_empty();
    let url = operator_url(file.service.as_ref());
    let mut profile = crate::config::Profile::from_url(&url);
    profile.name = None;
    let mut warnings = Vec::new();
    let mut snapshot = std::mem::take(&mut file.snapshot);
    if let Some(svc) = file.service.as_ref() {
        match profile.operator.apply_declared(svc) {
            Some(unused) if !unused.is_empty() => {
                warnings.push(crate::replay::unused_declaration(&unused))
            }
            Some(_) => {}
            None => warnings.push(crate::replay::UNDECLARED.to_owned()),
        }
        // Where the requests went, unless it is the service's own endpoint (9.10 F3: a trace of
        // an S3-compatible service reproduced against AWS).
        for (k, v) in svc
            .endpoint
            .as_deref()
            .map(|e| service_endpoint(&svc.scheme, &svc.name, e))
            .unwrap_or_default()
        {
            profile.operator.options.insert(k.to_owned(), v);
        }
    }
    if profile.operator.http.version == crate::net::HttpVersion::Auto
        && snapshot.connections.http2_requests > 0
        && snapshot.connections.http1_requests == 0
    {
        profile.operator.http.version = crate::net::HttpVersion::H2;
    }
    let knobs = crate::config::Knobs::of(&profile);
    let ended_at = parse_rfc3339(&file.created_at).unwrap_or_else(SystemTime::now);
    let started_at = Duration::try_from_secs_f64(snapshot.elapsed_s.max(0.0))
        .ok()
        .and_then(|d| ended_at.checked_sub(d))
        .unwrap_or(ended_at);
    // Its tag from the file: two traces that started in the same second keep apart in Compare
    // and the CLI's table (9.11 B1: both read `…-0000`).
    let tag = path
        .display()
        .to_string()
        .bytes()
        .fold(0x811c_9dc5u32, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        }) as u16;
    let run_id = RunId::at(started_at, tag);
    if !has_rows {
        warnings.push(
            "the trace holds aggregates only (a snapshot saved without its requests): findings that read requests are not derived"
                .to_owned(),
        );
    }
    super::normalize::answered(&mut snapshot, &mut rows, true);
    let mut run = super::build_run(super::ReportInput {
        run_id: &run_id,
        target_name: None,
        profile: &profile,
        knobs: &knobs,
        effective: Default::default(),
        snapshot,
        trace: rows,
        cleanup: Default::default(),
        warnings,
        started_at,
        ended_at,
        spec: Some(super::RunSpec::new(&profile, url.clone())),
    });
    let r = &mut run.report;
    r.run.source = RunSource::Trace;
    r.recorded_workload = workload.map(|w| super::RecordedWorkload {
        fingerprint: crate::replay::fingerprint(&w),
        ops_count: w.ops.len() as u64,
        window_s: w.complete_us as f64 / 1e6,
        log: Some(std::sync::Arc::new(w)),
    });
    // The file as it was given: what `oprobe show` takes to open it again (`show_ref`).
    r.run.label = Some(path.display().to_string());
    r.run.oprobe_version = file.oprobe_trace_version.clone();
    r.run.app_opendal = file.service.as_ref().and_then(|s| s.opendal.clone());
    // The layer records the remote addresses (`network.remotes`), not the endpoint URL: no
    // default endpoint is guessed from the scheme.
    r.target.endpoint = None;
    // The machine that recorded the trace is not in the file; this one only opened it.
    r.run.host = HostInfo::default();
    // No workload: oprobe drove nothing (the window is how long the layer recorded).
    r.workload = WorkloadInfo {
        duration_s: r.run.window_s,
        ..Default::default()
    };
    if let Some(why) = unlabelled(&run) {
        run.report.warnings.push(why);
    }
    let r = &mut run.report;
    if file.service.is_none() {
        r.target.display = "unknown service".into();
        r.target.scheme = "unknown".into();
    }
    // Findings from the operations (or from aggregates alone when saved without rows).
    let mut findings = if has_ops {
        let view = observed_view(&run);
        let mut f = crate::analysis::findings::derive(&view);
        f.retain(|x| match x.code.as_str() {
            // These judge `read.concurrent` / `write.concurrent`, which the trace does not
            // know: keep them only when the requests really were sequential.
            "small_ranges" => sequential(&run, crate::trace::Api::GetObject),
            "slow_multipart" => sequential(&run, crate::trace::Api::UploadPart),
            _ => true,
        });
        f
    } else {
        let mut f = crate::analysis::findings::derive(&run);
        for x in &mut f {
            x.evidence.op_ids.clear();
        }
        f
    };
    findings.retain(|f| {
        TRACE_FINDINGS.contains(&f.code.as_str())
            || (has_ops && OP_TRACE_FINDINGS.contains(&f.code.as_str()))
    });
    let file_ref = super::spec::shell_quote(&path.display().to_string());
    let run_cmd = match run.report.recorded_workload {
        Some(_) => replay_command(&path.display().to_string()),
        None => run_command(&run.report),
    };
    for f in &mut findings {
        f.remedy.next = Some(next_command(&file_ref, &run_cmd, f));
    }
    run.report.findings = findings;
    super::build::finish(&mut run);
    for f in &mut run.report.findings {
        if f.code == "invalid_run" {
            f.remedy.next = Some(format!("oprobe show {file_ref} --detail"));
        }
    }
    if !has_rows {
        // The file kept no rows: the only ones are the slowest operations rebuilt from the
        // aggregates, which no range or grouping may stand for (`show --since/--by` refuse).
        let r = &mut run.report;
        r.sampling.kept_ops_count = 0;
        r.sampling.kept_requests_count = 0;
        r.sampling.kept_ratio = 0.0;
        r.run.trace.ops_kept_count = 0;
        r.run.trace.requests_kept_count = 0;
        r.run.trace.sample_ratio = 0.0;
        r.run.sampled = true;
    }
    Ok(run)
}

/// `oprobe run OPERATOR --replay FILE`: the recorded workload on an operator the user names. A
/// bucket for tests, not the one recorded: a replay writes, and sends the load again.
pub(crate) fn replay_command(file: &str) -> String {
    format!(
        "oprobe run OPERATOR --replay {}",
        super::spec::shell_quote(file)
    )
}

/// The next command of a finding of a trace: a remedy is proven on a run oprobe drives
/// (`run`: [`replay_command`] or [`run_command`], then `oprobe prove`), never on the trace.
fn next_command(file: &str, run: &str, f: &Finding) -> String {
    match f.code.as_str() {
        "errors" if f.remedy.path.is_none() => format!("oprobe show {file} --by api"),
        "invalid_run" | "serial_reads" => format!("oprobe show {file} --detail"),
        _ => run.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A trace of an S3-compatible service reproduces against that service, not AWS (9.9 kept
    /// only private addresses: R2, B2, Wasabi or a public MinIO reproduced as a bare
    /// `s3://bucket`, sent to AWS with whatever credentials were around, F3).
    #[test]
    fn a_trace_reproduces_against_the_service_it_recorded() {
        let none: Vec<(&str, String)> = Vec::new();
        for (scheme, bucket, e) in [
            ("s3", "bkt", "https://bkt.s3.us-west-2.amazonaws.com"),
            ("s3", "bkt", "https://s3.amazonaws.com"),
            ("gcs", "bkt", "https://storage.googleapis.com"),
            ("azblob", "c", "https://acct.blob.core.windows.net"),
        ] {
            assert_eq!(service_endpoint(scheme, bucket, e), none, "{e}");
        }
        assert_eq!(
            service_endpoint("s3", "bkt", "https://acct.r2.cloudflarestorage.com"),
            [(
                "endpoint",
                "https://acct.r2.cloudflarestorage.com".to_owned()
            )]
        );
        assert_eq!(
            service_endpoint("s3", "bkt", "http://minio.example.com:9000"),
            [("endpoint", "http://minio.example.com:9000".to_owned())]
        );
        assert_eq!(
            service_endpoint("s3", "bkt", "https://BKT.s3.wasabisys.com"),
            [
                ("endpoint", "https://s3.wasabisys.com".to_owned()),
                ("enable_virtual_host_style", "true".to_owned())
            ]
        );
        assert_eq!(
            service_endpoint("s3", "bkt", "https://bkt.s3.wasabisys.com"),
            [
                ("endpoint", "https://s3.wasabisys.com".to_owned()),
                ("enable_virtual_host_style", "true".to_owned())
            ]
        );
    }

    #[test]
    fn operator_urls_name_the_service() {
        let s = |scheme: &str, name: &str, root: &str| ServiceRecord {
            scheme: scheme.into(),
            name: name.into(),
            root: root.into(),
            ..Default::default()
        };
        assert_eq!(operator_url(None), "unknown://");
        assert_eq!(operator_url(Some(&s("s3", "bkt", "/"))), "s3://bkt");
        assert_eq!(operator_url(Some(&s("s3", "bkt", "/a/b/"))), "s3://bkt/a/b");
        assert_eq!(operator_url(Some(&s("memory", "0x1", "/"))), "memory://");
        assert_eq!(operator_url(Some(&s("fs", "", "/tmp/x/"))), "fs:///tmp/x");
    }

    /// The command reproduces the traffic: the application's concurrency (rate × latency) and
    /// the size of what it read whole. 9.3 named only the preset.
    #[test]
    fn the_run_command_reproduces_the_traffic() {
        let mut r = crate::report::fixture::report();
        r.spec.operator_ref = "s3://bkt/data".into();
        r.network.remotes.clear();
        let verb = |name: &str, count: u64, ops_per_s: f64, mean_ms: f64, bytes: f64| {
            crate::trace::VerbStats {
                verb: name.into(),
                count,
                ops_per_s,
                latency: crate::trace::Quantiles {
                    mean: mean_ms,
                    ..Default::default()
                },
                bytes_per_op: bytes,
                ..Default::default()
            }
        };
        // 400 reads/s of 30 ms and 50 stats/s of 20 ms: 13 in flight; ~1.5 MiB objects.
        r.verbs = vec![
            verb("read.full", 4000, 400.0, 30.0, 1.6e6),
            verb("stat", 500, 50.0, 20.0, 0.0),
        ];
        // 9.9 L1: and its mix, 89 % reads and 11 % stats.
        assert_eq!(
            run_command(&r),
            r#"oprobe run OPERATOR -c 13 --object-size 2MiB --set 'mix=[{"weight":89,"op":"read"},{"weight":11,"op":"stat"}]'"#
        );
        r.verbs[0].bytes_per_op = 60_000.0;
        assert!(run_command(&r).contains("--object-size 59KiB"));
        // Never the traced bucket, nor the endpoint its requests went to.
        r.spec
            .profile
            .operator
            .set("options.endpoint", "https://prod.example.com")
            .unwrap();
        let said = format!("{:?}", next_step(&r));
        assert!(
            !said.contains("bkt") && !said.contains("prod.example"),
            "{said}"
        );
        assert!(said.contains("a test bucket"), "{said}");
        // Range reads: what moved is the range, not the object; the run reads ranges of it.
        r.verbs = vec![verb("read.range", 900, 90.0, 10.0, 8192.0)];
        assert_eq!(
            run_command(&r),
            r#"oprobe run OPERATOR --preset range-reads -c 1 --set 'mix=[{"weight":100,"op":"read","size":"8KiB"}]'"#
        );
    }

    /// 9.9 L1: the run a trace names reproduces its mix, range sizes and hot keys, with keys
    /// `--set` takes; a run of it applies them.
    /// A trace of range reads only reproduces on objects that hold its ranges: the
    /// `range-reads` preset's 16 MiB objects made its 32 MiB ranges whole-object reads (9.11 A3).
    #[test]
    fn range_reads_reproduce_on_objects_that_hold_their_ranges() {
        let mut r = crate::report::fixture::report();
        r.spec.operator_ref = "s3://bkt/data".into();
        r.network.remotes.clear();
        r.verbs = vec![crate::trace::VerbStats {
            verb: "read.range".into(),
            count: 100,
            ops_per_s: 10.0,
            bytes_per_op: 32.0 * 1024.0 * 1024.0,
            ..Default::default()
        }];
        let (_, sets) = reproduction(&r).unwrap();
        let get = |k: &str| sets.iter().find(|s| s.0 == k).map(|s| s.1.clone());
        assert_eq!(get("preset").as_deref(), Some("range-reads"), "{sets:?}");
        let size: crate::util::ByteSize = get("object_size")
            .unwrap_or_else(|| panic!("{sets:?}"))
            .parse()
            .unwrap();
        assert!(size.0 >= 32 << 20, "{size}");
    }

    #[test]
    fn the_reproduction_keeps_the_mix_ranges_and_hot_keys() {
        let mut r = crate::report::fixture::report();
        r.spec.operator_ref = "s3://bkt/data".into();
        r.network.remotes.clear();
        let verb = |name: &str, count: u64, bytes: f64| crate::trace::VerbStats {
            verb: name.into(),
            count,
            ops_per_s: count as f64 / 10.0,
            latency: crate::trace::Quantiles {
                mean: 10.0,
                ..Default::default()
            },
            bytes_per_op: bytes,
            ..Default::default()
        };
        r.verbs = vec![
            verb("read.range", 900, 256.0 * 1024.0),
            verb("write", 100, 64.0 * 1024.0),
        ];
        r.findings.push(crate::model::Finding {
            code: "key_limit".into(),
            ..Default::default()
        });
        r.dimensions.cold_warm = vec![crate::model::DimensionSlice {
            key: "cold".into(),
            ops_count: 200,
            ..Default::default()
        }];
        r.dimensions.hot_keys = (0..20)
            .map(|i| crate::model::HotKey {
                key: format!("k{i}"),
                share_ratio: if i < 4 { 0.15 } else { 0.002 },
                ..Default::default()
            })
            .collect();
        let (url, sets) = reproduction(&r).unwrap();
        assert_eq!(url, "s3://bkt/data");
        let get = |k: &str| sets.iter().find(|s| s.0 == k).map(|s| s.1.clone());
        assert_eq!(
            get("mix").unwrap(),
            r#"[{"weight":90,"op":"read","size":"256KiB"},{"weight":10,"op":"write","size":"64KiB"}]"#
        );
        assert_eq!(get("objects").unwrap(), "200");
        assert_eq!(get("access").unwrap(), "hotset:0.020/0.60");
        // Objects hold the ranges read from them (9.9 sized them from the 64 KiB writes, so a
        // 256 KiB range read a whole object, F6).
        let size: crate::util::ByteSize = get("object_size").unwrap().parse().unwrap();
        assert!(size.0 >= 256 << 10, "{size}");
        let mut o = crate::model::spec::Overrides::new();
        for (k, v) in &sets {
            o.set(k, v).unwrap();
        }
        let mut p = crate::config::Profile::from_url(&url);
        o.apply(&mut p, &mut None).unwrap();
        assert_eq!(p.workload.mix.len(), 2);
        assert!(matches!(
            p.workload.access,
            crate::config::Access::Hotset { .. }
        ));
        // Without a hot-key finding, the access stays even.
        r.findings.clear();
        let (_, sets) = reproduction(&r).unwrap();
        assert!(!sets.iter().any(|s| s.0 == "access"));
    }

    #[test]
    fn rfc3339_parses() {
        let t = parse_rfc3339("2026-11-22T10:00:05Z").unwrap();
        assert_eq!(crate::util::fmt_rfc3339(t), "2026-11-22T10:00:05Z");
        assert!(parse_rfc3339("garbage").is_none());
    }

    #[test]
    fn custom_endpoint_handles_multi_addr_private_and_cgnat() {
        let report_with = |addrs: &[&str], tls: &str| {
            let p = crate::config::Profile::from_url("s3://bkt");
            let k = crate::config::Knobs::of(&p);
            let mut run = crate::model::build_run(crate::model::ReportInput {
                run_id: &RunId::new(),
                target_name: None,
                profile: &p,
                knobs: &k,
                effective: Default::default(),
                snapshot: Default::default(),
                trace: Default::default(),
                cleanup: Default::default(),
                warnings: Vec::new(),
                started_at: SystemTime::now(),
                ended_at: SystemTime::now(),
                spec: None,
            });
            run.report.network.tls.version = tls.to_owned();
            run.report.network.remotes = addrs
                .iter()
                .map(|a| RemoteStats {
                    remote: (*a).to_owned(),
                    requests_count: 1,
                    ..Default::default()
                })
                .collect();
            run.report
        };
        assert_eq!(
            custom_endpoint(&report_with(&["[::1]:9000", "127.0.0.1:9000"], "")),
            Some("http://127.0.0.1:9000".into())
        );
        assert_eq!(
            custom_endpoint(&report_with(&["10.0.1.2:9000", "10.0.1.3:9000"], "TLSv1.3")),
            Some("https://10.0.1.2:9000".into())
        );
        assert_eq!(
            custom_endpoint(&report_with(&["100.80.1.2:9000"], "")),
            Some("http://100.80.1.2:9000".into())
        );
        assert_eq!(
            custom_endpoint(&report_with(
                &["52.216.1.2:443", "52.216.1.3:443"],
                "TLSv1.3"
            )),
            None
        );
    }
}
