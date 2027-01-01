//! What a recording means, before a report is built from it (18.3).
//!
//! Two things the recorder writes down are not what they look like:
//! - a `stat` answered "not found" is how `Operator::exists` says no, and an application that
//!   reads a key it may not have (a cache) is told the same way. The operation got its answer:
//!   [`answered`] takes it out of the failures, for files saved before as well, and keeps its
//!   count (`resilience.absent_ops_count`);
//! - the window closes a few µs into an interval. [`fold_sliver`] folds that interval into the
//!   one before it: its rates, over 50 µs or a clamp of it, drew a collapse to nothing at the
//!   end of every chart.

use crate::trace::{Snapshot, TimelinePoint, TraceRows, VerbInterval};

/// The share of an interval that must lie in the window for the interval to stand alone.
const SLIVER: f64 = 0.05;

/// The columns of `step` seconds a `window` is drawn in: a sliver at the end is the last
/// column's.
pub(crate) fn columns(window: f64, step: f64) -> usize {
    (window / step.max(1e-9) - SLIVER).ceil().max(1.0) as usize
}

/// Whether a failure says that the object does not exist.
pub(crate) fn is_not_found(class: &str) -> bool {
    class.contains("not_found")
}

/// Count the operations that were answered "not found" as answered: the `stat`s, and with
/// `reads` the reads too (18.5: 151 misses of a cache were "[Critical] 33.41% of operations
/// failed", and stood before the 55 operations that had failed). A run oprobe drives reads the
/// objects it wrote: there a missing one is a failure. Idempotent.
pub(crate) fn answered(s: &mut Snapshot, trace: &mut TraceRows, reads: bool) {
    unlose_requests(s, trace);
    let verbs: Vec<String> = (s.verbs.iter())
        .map(|v| v.verb.clone())
        .filter(|v| v == "stat" || (reads && v.starts_with("read")))
        .collect();
    for verb in verbs {
        answered_verb(s, trace, &verb);
    }
}

fn answered_verb(s: &mut Snapshot, trace: &mut TraceRows, verb: &str) {
    let failed = s.summary.failed_ops;
    let not_found: u64 = (s.resilience.error_classes.iter())
        .filter(|(k, _)| is_not_found(k))
        .map(|(_, n)| n)
        .sum();
    let stats = s
        .verbs
        .iter()
        .find(|v| v.verb == verb)
        .map_or(0, |v| v.errors);
    let mut kept = 0.0;
    for o in &mut trace.ops {
        let absent = !o.ok
            && o.verb == verb
            && (o.error_code == Some(crate::trace::rows::FailureCode::StorageNotFound)
                || o.error.as_deref().is_some_and(is_not_found));
        if absent {
            kept += if o.t_us >= 0 { o.weight } else { 0.0 };
            (o.ok, o.error, o.error_code) = (true, None, None);
        }
    }
    // The counters are exact and the rows may be a sample: the rows only say how the failures
    // split where the counters leave it open.
    let least = (not_found + stats).saturating_sub(failed);
    let n = (kept.round() as u64).clamp(least, not_found.min(stats).max(least));
    if n == 0 || failed == 0 {
        return;
    }
    for o in &mut s.slow_ops {
        if o.verb == verb && o.error.as_deref().is_some_and(is_not_found) {
            o.error = None;
        }
    }
    let of_stats = |errors: u64| share(errors, n, stats);
    let of_all = |errors: u64| share(errors, n, failed);
    s.summary.failed_ops = failed.saturating_sub(n);
    s.resilience.failed_ops = s.resilience.failed_ops.saturating_sub(n);
    s.resilience.absent_ops += n;
    let ops = s.summary.ops.max(1) as f64;
    s.summary.error_rate = s.summary.failed_ops as f64 / ops;
    s.summary.ops_per_s += n as f64 / s.elapsed_s.max(1e-9);
    let mut left = n;
    s.resilience.error_classes.retain(|k, count| {
        if is_not_found(k) {
            let taken = left.min(*count);
            *count -= taken;
            left -= taken;
        }
        *count > 0
    });
    for v in s.verbs.iter_mut().filter(|v| v.verb == verb) {
        v.errors = v.errors.saturating_sub(n);
    }
    for p in &mut s.timeline {
        let mut answered = 0;
        let mut ended = 0;
        for v in p.verbs.iter_mut().filter(|v| v.verb == verb) {
            // Failures are counted where they ended, successes where they started.
            let ok = of_stats(v.ops_count.saturating_sub(v.ok_ops_count));
            let err = of_stats(v.errors_count);
            v.ok_ops_count += ok;
            v.errors_count -= err;
            answered += ok;
            ended += err;
        }
        if p.verbs.is_empty() {
            answered = of_all(p.ops_count.saturating_sub(p.ok_ops_count));
            ended = of_all(p.errors);
        }
        let ok = p.ok_ops_count + answered;
        // The interval's own length in the window is in its rates.
        p.goodput_ops_per_s = if p.ops_count > 0 {
            p.ops_per_s * ok as f64 / p.ops_count as f64
        } else {
            p.goodput_ops_per_s
        };
        p.ok_ops_count = ok;
        p.errors = p.errors.saturating_sub(ended);
        if let Some(d) = &mut p.drain {
            let mut drained = 0;
            for v in d.verbs.iter_mut().filter(|v| v.verb == verb) {
                let err = of_stats(v.errors_count);
                v.errors_count -= err;
                drained += err;
            }
            d.errors_count = d.errors_count.saturating_sub(drained);
        }
    }
    // The dimensions and units do not say which operation failed: exact when every failure was
    // one of these.
    if let Some(d) = &mut s.dimensions {
        for x in (d.prefixes.iter_mut())
            .chain(&mut d.cold_warm)
            .chain(&mut d.labels)
        {
            x.errors_count -= of_all(x.errors_count);
        }
    }
    for u in &mut s.units {
        u.with_errors_count -= of_all(u.with_errors_count);
    }
}

/// `errors · n ÷ of`, all of them when `n` is all.
fn share(errors: u64, n: u64, of: u64) -> u64 {
    if n >= of {
        return errors;
    }
    ((errors as f64 * n as f64 / of as f64).round() as u64).min(errors)
}

/// An answer of 404 is no lost connection: an in-process service (`fs`) answers with an error
/// and no HTTP, which the recorder counts as one.
fn unlose_requests(s: &mut Snapshot, trace: &mut TraceRows) {
    if s.resilience.network_errors == 0 {
        return;
    }
    let weights: crate::util::IdMap<f64> = trace.ops.iter().map(|o| (o.op_id, o.weight)).collect();
    let mut lost = 0.0;
    for q in &mut trace.reqs {
        if q.status == 404 && q.error.is_some() && !q.detail.as_ref().is_some_and(|d| d.cut) {
            q.error = None;
            if q.t_us >= 0 {
                lost += weights.get(&q.op_id).copied().unwrap_or(1.0);
            }
        }
    }
    let answered: u64 = s.apis.iter().filter_map(|a| a.status.get(&404)).sum();
    let n = (lost.round() as u64).min(answered);
    s.resilience.network_errors = s.resilience.network_errors.saturating_sub(n);
}

/// The last interval, when less than [`SLIVER`] of it lies in the window, folded into the one
/// before it. Idempotent.
pub(crate) fn fold_sliver(t: &mut Vec<TimelinePoint>, elapsed_s: f64) {
    let Some(last) = t.last() else { return };
    let covered = elapsed_s - last.t_s;
    if t.len() < 2 || covered < 0.0 || covered >= SLIVER * last.len_s {
        return;
    }
    let s = t.pop().expect("two intervals");
    let p = t.last_mut().expect("one interval");
    let before = p.len_s.max(1e-9);
    let len = before + covered;
    // Each rate is what happened over the time of both.
    let rate = |was: f64, more: f64| (was * before + more) / len;
    p.ops_per_s = rate(p.ops_per_s, s.ops_count as f64);
    p.goodput_ops_per_s = rate(p.goodput_ops_per_s, s.ok_ops_count as f64);
    let after = s.drain.as_ref().map_or(0, |d| d.requests_count);
    let sent = s.requests_count.saturating_sub(after);
    p.requests_per_s = rate(p.requests_per_s, sent as f64);
    // The sliver's rate is over its length in the window, at least 50 ms.
    p.mib_per_s = rate(p.mib_per_s, s.mib_per_s * covered.max(0.05));
    p.max_ms = p.max_ms.max(s.max_ms);
    p.ops_count += s.ops_count;
    p.ok_ops_count += s.ok_ops_count;
    p.errors += s.errors;
    p.throttled += s.throttled;
    p.throttled_ops += s.throttled_ops;
    p.missed_arrivals += s.missed_arrivals;
    p.requests_count += s.requests_count;
    p.retries_count += s.retries_count;
    p.new_connections += s.new_connections;
    p.inflight_peak = p.inflight_peak.max(s.inflight_peak);
    p.client_stalled_ms += s.client_stalled_ms;
    p.cpu_ratio = p.cpu_ratio.or(s.cpu_ratio);
    add_rows(&mut p.latency_rows_count, &s.latency_rows_count);
    match (&mut p.drain, s.drain) {
        (Some(d), Some(more)) => {
            d.len_s = d.len_s.max(more.len_s);
            d.requests_count += more.requests_count;
            d.retries_count += more.retries_count;
            d.throttled_count += more.throttled_count;
            d.errors_count += more.errors_count;
            d.new_connections_count += more.new_connections_count;
            add_verbs(&mut d.verbs, more.verbs);
        }
        (none, more) => *none = none.take().or(more),
    }
    add_verbs(&mut p.verbs, s.verbs);
}

fn add_rows(a: &mut Vec<u64>, b: &[u64]) {
    if a.len() < b.len() {
        a.resize(b.len(), 0);
    }
    a.iter_mut().zip(b).for_each(|(x, y)| *x += y);
}

fn add_verbs(a: &mut Vec<VerbInterval>, b: Vec<VerbInterval>) {
    for v in b {
        let Some(x) = a.iter_mut().find(|x| x.verb == v.verb) else {
            a.push(v);
            continue;
        };
        x.ops_count += v.ops_count;
        x.ok_ops_count += v.ok_ops_count;
        x.errors_count += v.errors_count;
        x.throttled_count += v.throttled_count;
        x.latency_sum_ms += v.latency_sum_ms;
        add_rows(&mut x.latency_rows_count, &v.latency_rows_count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{OpRow, Run, RunId};
    use crate::trace::rows::FailureCode;

    /// The run built from a recording of `ops` operations of `verb`, those of `fails` failed
    /// with `code`; its counters agree with its rows.
    fn built(ops: u64, verb: &'static str, fails: &[(u64, FailureCode, &str)]) -> Run {
        let (mut s, mut trace) = (Snapshot::default(), TraceRows::default());
        s.elapsed_s = 6.0;
        for i in 0..ops {
            let mut o: OpRow =
                crate::analysis::simulate::tests::op(i + 1, i as i64 * 10_000, 9_000);
            o.verb = verb.into();
            if let Some((_, code, class)) = fails.iter().find(|f| i % 6 == f.0) {
                (o.ok, o.error_code) = (false, Some(*code));
                *s.resilience
                    .error_classes
                    .entry((*class).into())
                    .or_default() += 1;
            }
            let mut q = crate::analysis::outliers::test_req(o.t_us, 9_000);
            q.op_id = o.op_id;
            q.api = crate::trace::Api::HeadObject;
            q.status = if o.ok { 200 } else { 404 };
            trace.reqs.push(q);
            trace.ops.push(o);
        }
        let failed = trace.ops.iter().filter(|o| !o.ok).count() as u64;
        s.summary.ops = ops;
        s.summary.failed_ops = failed;
        s.summary.error_rate = failed as f64 / ops as f64;
        s.summary.ops_per_s = (ops - failed) as f64 / s.elapsed_s;
        s.resilience.failed_ops = failed;
        s.verbs = vec![crate::trace::VerbStats {
            verb: verb.into(),
            count: ops,
            errors: failed,
            ..Default::default()
        }];
        s.timeline = vec![TimelinePoint {
            len_s: 6.0,
            ops_count: ops,
            ok_ops_count: ops - failed,
            errors: failed,
            ops_per_s: ops as f64 / 6.0,
            goodput_ops_per_s: (ops - failed) as f64 / 6.0,
            ..Default::default()
        }];
        let p = crate::config::Profile::from_url("s3://bkt");
        crate::model::build_run(crate::model::ReportInput {
            run_id: &RunId::new(),
            target_name: None,
            profile: &p,
            knobs: &crate::config::Knobs::of(&p),
            effective: Default::default(),
            snapshot: s,
            trace,
            cleanup: Default::default(),
            warnings: Vec::new(),
            started_at: std::time::SystemTime::now(),
            ended_at: std::time::SystemTime::now(),
            spec: None,
        })
    }

    const ABSENT: (FailureCode, &str) = (FailureCode::StorageNotFound, "not_found");

    /// 18.2: "[Critical] 25.00% of operations failed" of an uploader that asked `exists` first.
    #[test]
    fn a_stat_answered_not_found_is_no_failure() {
        let run = built(600, "stat", &[(1, ABSENT.0, ABSENT.1)]);
        let r = &run.report;
        assert_eq!((r.summary.failed_ops, r.summary.error_rate), (0, 0.0));
        assert_eq!(r.resilience.failed_ops, 0);
        assert!(r.resilience.error_classes.is_empty());
        assert_eq!(r.verbs[0].errors, 0);
        assert_eq!((r.timeline[0].errors, r.timeline[0].ok_ops_count), (0, 600));
        assert!((r.timeline[0].goodput_ops_per_s - 100.0).abs() < 1e-9);
        assert!((r.summary.ops_per_s - 100.0).abs() < 1e-9);
        assert!(r.findings.is_empty(), "{:#?}", r.findings);
        assert!(run.ops.iter().all(|o| o.ok));
    }

    #[test]
    fn other_failures_of_a_stat_and_missing_reads_stay() {
        let denied = (3, FailureCode::AuthDenied, "permission_denied");
        let run = built(600, "stat", &[(1, ABSENT.0, ABSENT.1), denied]);
        let r = &run.report;
        assert_eq!(r.summary.failed_ops, 100);
        assert_eq!(r.resilience.error_classes.len(), 1);
        assert_eq!(r.resilience.error_classes["permission_denied"], 100);
        assert_eq!(r.timeline[0].errors, 100);
        let run = built(600, "read", &[(1, ABSENT.0, ABSENT.1)]);
        assert_eq!(run.report.summary.failed_ops, 100);
    }

    /// 18.4: 151 misses of a compiler cache were "[Critical] 33.41% of operations failed", and
    /// of the 55 operations that had failed beside them nothing was said.
    #[test]
    fn an_application_s_read_answered_not_found_is_no_failure() {
        let (mut s, mut trace) = (Snapshot::default(), TraceRows::default());
        s.elapsed_s = 10.0;
        for i in 0..300u64 {
            let mut o: OpRow =
                crate::analysis::simulate::tests::op(i + 1, i as i64 * 10_000, 9_000);
            o.verb = if i < 200 { "read.full" } else { "stat" }.into();
            o.error_code = match i {
                0..100 => Some(FailureCode::StorageNotFound),
                100..130 => Some(FailureCode::Internal),
                200..210 => Some(FailureCode::StorageNotFound),
                _ => None,
            };
            o.ok = o.error_code.is_none();
            trace.ops.push(o);
        }
        s.summary.ops = 300;
        (s.summary.failed_ops, s.resilience.failed_ops) = (140, 140);
        s.resilience.error_classes = [
            ("not_found".to_owned(), 110),
            ("server_error".to_owned(), 30),
        ]
        .into();
        let verb = |verb: &str, count, errors| crate::trace::VerbStats {
            verb: verb.into(),
            count,
            errors,
            ..Default::default()
        };
        s.verbs = vec![verb("read.full", 200, 130), verb("stat", 100, 10)];
        for _ in 0..2 {
            answered(&mut s, &mut trace, true);
            assert_eq!((s.summary.failed_ops, s.resilience.failed_ops), (30, 30));
            assert_eq!(s.resilience.absent_ops, 110, "the count stays");
            assert_eq!(
                s.resilience.error_classes,
                [("server_error".to_owned(), 30)].into()
            );
            assert_eq!((s.verbs[0].errors, s.verbs[1].errors), (30, 0));
            assert_eq!(trace.ops.iter().filter(|o| !o.ok).count(), 30);
        }
    }

    /// `fs` answers "not found" with an error and no HTTP: 18.2 said that 200 of 600 requests
    /// lost their connection.
    #[test]
    fn a_missing_file_is_no_lost_connection() {
        let mut s = Snapshot::default();
        s.resilience.network_errors = 3;
        s.apis = vec![crate::trace::ApiStats {
            status: [(404, 2)].into(),
            ..Default::default()
        }];
        let mut trace = TraceRows::default();
        for status in [404, 404, 0] {
            let mut q = crate::analysis::outliers::test_req(0, 100);
            (q.status, q.error) = (status, Some("no such file".into()));
            trace.reqs.push(q);
        }
        for _ in 0..2 {
            answered(&mut s, &mut trace, false);
            assert_eq!(s.resilience.network_errors, 1);
            assert_eq!(trace.reqs.iter().filter(|q| q.error.is_some()).count(), 1);
        }
    }

    #[test]
    fn a_sliver_at_the_end_is_the_interval_before_it() {
        let p = |t_s: f64, ops: u64, rate: f64| TimelinePoint {
            t_s,
            len_s: 1.0,
            ops_count: ops,
            ok_ops_count: ops,
            ops_per_s: rate,
            goodput_ops_per_s: rate,
            requests_count: ops,
            requests_per_s: rate,
            ..Default::default()
        };
        let all = vec![p(0.0, 100, 100.0), p(1.0, 100, 100.0), p(2.0, 0, 0.0)];
        let mut t = all.clone();
        fold_sliver(&mut t, 2.000_05);
        assert_eq!(t.len(), 2);
        assert!((t[1].ops_per_s - 100.0).abs() < 0.1, "{:?}", t[1]);
        fold_sliver(&mut t, 2.000_05);
        assert_eq!(t.len(), 2, "folded once");
        // An operation that started in it is still counted.
        let mut t = vec![p(0.0, 100, 100.0), p(1.0, 1, 20.0)];
        fold_sliver(&mut t, 1.01);
        assert_eq!((t.len(), t[0].ops_count), (1, 101));
        // Half an interval stands alone, and so does the only one.
        let mut t = all;
        fold_sliver(&mut t, 2.5);
        assert_eq!(t.len(), 3);
        let mut one = vec![p(0.0, 1, 1.0)];
        fold_sliver(&mut one, 0.01);
        assert_eq!(one.len(), 1);
        assert_eq!(
            (
                columns(2.000_05, 1.0),
                columns(2.5, 1.0),
                columns(0.01, 1.0)
            ),
            (2, 3, 1)
        );
    }
}
