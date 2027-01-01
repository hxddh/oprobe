use super::*;

/// 10.0: on a link that takes 2 s per 32 MiB write, the default 1 s trial finished no
/// operation, and the prove judged nothing ("the current operator's trial has no goodput").
/// The default window holds a few operations per worker at the run's median, within the
/// run's own duration; a window the user gave is theirs.
#[test]
fn the_default_trial_holds_a_few_operations() {
    let s = Duration::from_secs;
    let ms = Duration::from_millis;
    // Fast operations: the default.
    assert_eq!(
        trial_window(None, s(1), s(10), 5.0, None).unwrap(),
        (s(1), None)
    );
    // 2 s operations: four of them, within the run's 10 s.
    let (w, why) = trial_window(None, s(1), s(10), 2000.0, None).unwrap();
    assert_eq!(w, s(8));
    let why = why.unwrap();
    assert!(why.contains("2.00s at the median"), "{why}");
    // Never longer than the run.
    assert_eq!(
        trial_window(None, s(1), s(3), 2000.0, None).unwrap().0,
        s(3)
    );
    // The user's window stands, and a run shorter than half a second still gets that.
    assert_eq!(
        trial_window(Some("1s"), s(1), s(10), 2000.0, None).unwrap(),
        (s(1), None)
    );
    assert_eq!(
        trial_window(None, s(1), ms(100), 5.0, None).unwrap().0,
        ms(500)
    );
    // A change that needs a longer window (a hang the baseline must pay in full) gets it,
    // within the run, and says why.
    let (w, why) = trial_window(None, s(1), s(10), 5.0, Some((s(3), "two hangs"))).unwrap();
    assert_eq!(w, s(3));
    assert!(why.unwrap().contains("two hangs"));
    assert_eq!(
        trial_window(None, s(1), s(2), 5.0, Some((s(3), "two hangs")))
            .unwrap()
            .0,
        s(2)
    );
}

/// v10 P1.5 (defect 1): an improvement that costs the other performance metric beyond its
/// interval is a trade-off; within the interval, or on the good side, it stays improved.
#[test]
fn an_improvement_that_costs_goodput_is_a_trade_off() {
    let m = |metric: &str, estimate: f64, low: f64, high: f64| SecondaryMetric {
        metric: metric.into(),
        baseline: 1.0,
        candidate: 1.0,
        change: Interval {
            estimate,
            low,
            high,
        },
    };
    let lost = [m("goodput_ops_per_s", -0.217, -0.255, -0.178)];
    let (v, note) = trade_off_gate(ProveVerdict::Improved, ProveObjective::P99, &lost);
    assert_eq!(v, ProveVerdict::TradeOff);
    assert!(note.unwrap().contains("goodput -21.7 %"));
    // Inside its interval: not a regression.
    let noise = [m("goodput_ops_per_s", -0.05, -0.12, 0.02)];
    let (v, _) = trade_off_gate(ProveVerdict::Improved, ProveObjective::P99, &noise);
    assert_eq!(v, ProveVerdict::Improved);
    // A goodput objective reads the p99: slower beyond its interval is the cost.
    let slower = [
        m("p99_ms", 0.4, 0.1, 0.8),
        m("requests_per_op", 1.0, 0.9, 1.1),
    ];
    let (v, _) = trade_off_gate(ProveVerdict::Improved, ProveObjective::Goodput, &slower);
    assert_eq!(v, ProveVerdict::TradeOff);
    // A cost metric alone is what the remedy pays by design.
    let (v, _) = trade_off_gate(ProveVerdict::Improved, ProveObjective::P99, &slower);
    assert_eq!(v, ProveVerdict::Improved);
    // Leaning worse but undecided: the prove runs on. Decided either way, or within
    // the minimum effect: it does not.
    let wide = [m("goodput_ops_per_s", -0.074, -0.394, 0.415)];
    assert!(counterpart_open(ProveObjective::P99, &wide));
    assert!(!counterpart_open(ProveObjective::P99, &lost));
    let flat = [m("goodput_ops_per_s", -0.01, -0.3, 0.3)];
    assert!(!counterpart_open(ProveObjective::P99, &flat));
    let better = [m("goodput_ops_per_s", 0.2, -0.1, 0.5)];
    assert!(!counterpart_open(ProveObjective::P99, &better));
    assert!(!counterpart_open(ProveObjective::Goodput, &wide));
    let slower_open = [m("p99_ms", 0.2, -0.1, 0.5)];
    assert!(counterpart_open(ProveObjective::Goodput, &slower_open));
    // Only an improvement becomes a trade-off.
    let (v, _) = trade_off_gate(ProveVerdict::Inconclusive, ProveObjective::P99, &lost);
    assert_eq!(v, ProveVerdict::Inconclusive);
}

/// W2 (11.0): the trade-off gate keeps its error rate while the proof runs on for it. With
/// goodput truly unchanged and 10 % noise per pair, the rule "run on while goodput leans
/// worse undecided, then gate" relabelled an improvement `trade_off` in ~6 % of proofs
/// with 10.1's fixed-sample interval (the design rate is 2.5 %, one-sided). The secondary
/// interval is now sequential, like the objective's.
#[test]
fn the_trade_off_gate_keeps_its_error_rate_when_the_proof_runs_on() {
    // A small deterministic generator (normal by Box–Muller).
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut uniform = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut normal = move || {
        let (u, v) = (uniform().max(1e-12), uniform());
        (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
    };
    let (max_pairs, sims, noise) = (12usize, 4000, 0.10);
    let mut false_trade_offs = 0;
    for _ in 0..sims {
        let mut a = Vec::new();
        let mut b = Vec::new();
        for pair in 0..max_pairs as u64 {
            let mk = |kind, g: f64| ProveTrial {
                kind,
                pair: Some(pair),
                ops_count: 100_000,
                ..trial(g, 10.0, true)
            };
            a.push(mk(TrialKind::Baseline, 100.0));
            b.push(mk(TrialKind::Candidate, 100.0 * (noise * normal()).exp()));
        }
        let orders = vec![false; max_pairs];
        // The objective decided at the third pair; the proof runs on while goodput leans
        // worse undecided.
        let mut k = 3;
        let sec = loop {
            let (ra, rb): (Vec<&ProveTrial>, Vec<&ProveTrial>) =
                (a[..k].iter().collect(), b[..k].iter().collect());
            let sec = secondary(ProveObjective::P99, &ra, &rb, &orders[..k], max_pairs);
            if k == max_pairs || !counterpart_open(ProveObjective::P99, &sec) {
                break sec;
            }
            k += 1;
        };
        let (v, _) = trade_off_gate(ProveVerdict::Improved, ProveObjective::P99, &sec);
        false_trade_offs += usize::from(v == ProveVerdict::TradeOff);
    }
    let rate = false_trade_offs as f64 / sims as f64;
    assert!(rate <= 0.03, "false trade-off rate {rate}");
}

/// 14.0: the total proof says "better" when goodput or p99 is, so it has two chances of a false
/// gain. With neither changed and 10 % noise per pair, at most 5 % of the proofs may claim one.
#[test]
fn a_total_proof_of_no_change_rarely_claims_a_gain() {
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut uniform = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut normal = move || {
        let (u, v) = (uniform().max(1e-12), uniform());
        (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
    };
    let (max_pairs, sims, noise) = (12usize, 4000, 0.10);
    let mut false_gains = 0;
    for _ in 0..sims {
        let mut objective = AbTest::new(true, 3, max_pairs);
        let mut other = AbTest::new(false, 3, max_pairs);
        let mut k = 0u64;
        loop {
            let side = |kind, g: f64, l: f64| ProveTrial {
                kind,
                pair: Some(k),
                ops_count: 100_000,
                ..trial(g, l, true)
            };
            let mut around = |v: f64| v * (noise * normal()).exp();
            let a = side(TrialKind::Baseline, around(100.0), around(10.0));
            let b = side(TrialKind::Candidate, around(100.0), around(10.0));
            other.push(ab_pair(ProveObjective::P99, &a, &b, k.is_multiple_of(2)));
            let d = objective.push(ab_pair(
                ProveObjective::Goodput,
                &a,
                &b,
                k.is_multiple_of(2),
            ));
            k += 1;
            if d != AbDecision::Continue {
                break;
            }
        }
        // `walk::either_metric`: the other metric is asked when the objective shows no gain.
        false_gains += usize::from(
            objective.verdict() == AbVerdict::Improved || other.verdict() == AbVerdict::Improved,
        );
    }
    let rate = false_gains as f64 / sims as f64;
    assert!(rate <= 0.05, "false gains {rate}");
}

fn trial(v: f64, p99: f64, feasible: bool) -> ProveTrial {
    ProveTrial {
        kind: TrialKind::Sizing,
        pair: None,
        value: None,
        run_id: String::new(),
        goodput_ops_per_s: v,
        p99_ms: p99,
        ops_count: 100,
        censored_ops_count: 0,
        requests_count: 100,
        throttled_count: if feasible { 0 } else { 10 },
        throttled_request_ratio: if feasible { 0.0 } else { 0.1 },
        error_ratio: 0.0,
        feasible,
        p99_spread_ratio: 0.0,
        backend_bytes: 0,
        stages: Vec::new(),
        units_count: None,
        unit_p50_ms: None,
        p50_ms: None,
        unit_mean_ms: None,
        unit_mean_error_ratio: 0.0,
        logical_bytes: 0,
    }
}

/// v10 P1.6: when the run's slowest operations outlive a trial, the prove says why its A
/// trials show a shorter tail and fewer errors than the run; when they do not, it is quiet.
#[test]
fn a_baseline_that_cannot_reproduce_the_run_says_why() {
    let mut a = trial(1180.0, 999.4, true);
    a.kind = TrialKind::Baseline;
    a.censored_ops_count = 60;
    let a = [&a, &a, &a];
    // lab://throttle: p99 1.01 s, up to 7 s, 0.55 % errors when retries ran out.
    let run = RunTail {
        p99_ms: 1009.4,
        max_ms: 7015.3,
        error_ratio: 0.0055,
        out_of_retries: 66,
    };
    let note = baseline_note(run, 1000.0, &a).expect("a note");
    assert!(note.contains("7.02s") || note.contains("7.0s"), "{note}");
    assert!(note.contains("p99"), "{note}");
    assert!(note.contains("0.55 %") && note.contains("66"), "{note}");
    assert!(note.contains("--trial"), "{note}");
    // The tail only: no word on errors.
    let tail_only = RunTail {
        error_ratio: 0.0,
        out_of_retries: 0,
        ..run
    };
    let note = baseline_note(tail_only, 1000.0, &a).expect("a note");
    assert!(!note.contains("error"), "{note}");
    // Every operation fits in a trial: nothing to say.
    let short = RunTail {
        p99_ms: 50.0,
        max_ms: 400.0,
        ..run
    };
    assert_eq!(baseline_note(short, 1000.0, &a), None);
    // Long operations, but the trials show the run's errors and its p99 fits: nothing.
    let fits = RunTail {
        p99_ms: 50.0,
        error_ratio: 0.0,
        out_of_retries: 0,
        ..run
    };
    assert_eq!(baseline_note(fits, 1000.0, &a), None);
}

/// B2: a sizing that ran no trial is unmeasured, never "no value met --max-throttle".
/// An inconclusive prove ends in what it means (9.10): within ±5 % it is decided on cost,
/// else more pairs or longer trials decide it. 11.1 U7: at the most pairs, the trial that
/// could decide it is named (and run by `next`), or the effect is below the noise this run
/// allows to measure.
#[test]
fn an_inconclusive_prove_says_what_it_means() {
    let iv = |l: f64, h: f64| Interval {
        estimate: (l + h) / 2.0,
        low: l,
        high: h,
    };
    let s = Duration::from_secs;
    let (cost, longer) = inconclusive_takeaway(&iv(-0.03, 0.04), 6, 6, s(1), s(30), false, None);
    assert!(cost.contains("decide on its cost"), "{cost}");
    assert_eq!(longer, None);
    // ±30 points around +10 %: trials (3×)² × 1.5 longer decide it, 14 s of a 30 s run.
    let (wide, longer) = inconclusive_takeaway(&iv(-0.2, 0.4), 12, 12, s(1), s(30), false, None);
    assert_eq!(longer, Some(s(14)), "{wide}");
    assert!(
        wide.contains("--trial 14s") && wide.contains("60 points") && !wide.contains("--pairs"),
        "{wide}"
    );
    // The run is too short to hold such a trial: there is too little data, and how much is
    // needed is said; not that the change does not help (17.0).
    let (noise, longer) = inconclusive_takeaway(&iv(-0.2, 0.4), 12, 12, s(1), s(8), false, None);
    assert_eq!(longer, None);
    assert!(
        noise.contains("too little data") && noise.contains("-d 14s"),
        "{noise}"
    );
    assert!(!noise.contains("keep the current operator"), "{noise}");
    let (recorded, _) = inconclusive_takeaway(&iv(-0.2, 0.4), 12, 12, s(1), s(8), true, None);
    assert!(recorded.contains("a recording of about 14s"), "{recorded}");
    assert!(!noise.contains("--trial"), "{noise}");
    // A plan of fewer pairs than the most: more pairs can decide it too.
    let (fewer, _) = inconclusive_takeaway(&iv(-0.2, 0.4), 6, 6, s(1), s(30), false, None);
    assert!(fewer.contains("--pairs"), "{fewer}");
    let (stopped, longer) = inconclusive_takeaway(&iv(-0.2, 0.4), 3, 6, s(1), s(30), false, None);
    assert!(stopped.contains("--pairs"), "{stopped}");
    assert_eq!(longer, None);
    // Stopped because more pairs cannot decide it: never "more pairs can" (18.1 said both).
    let (futile, longer) =
        inconclusive_takeaway(&iv(-0.06, 0.04), 7, 12, s(1), s(30), false, Some(0.08));
    assert!(futile.contains("8 % or more is ruled out"), "{futile}");
    assert!(!futile.contains("--pairs"), "{futile}");
    assert_eq!(longer, None);
    // A trial already at the window cap: a longer one is never suggested past it (11.1
    // suggested `--trial 5s` with a 4 s cap).
    let (capped, longer) = inconclusive_takeaway(&iv(0.02, 0.18), 12, 12, s(4), s(4), false, None);
    assert_eq!(longer, None, "{capped}");
    assert!(!capped.contains("--trial"), "{capped}");
}

#[test]
fn a_sizing_without_a_trial_is_unmeasured_not_infeasible() {
    let (v, feasible, why) = sizing_outcome((8, false), 0, 8);
    assert_eq!((v, feasible), (8, true));
    assert!(why.unwrap().contains("no sizing trial ran"));
    assert_eq!(sizing_outcome((16, false), 3, 8), (16, false, None));
    assert_eq!(sizing_outcome((16, true), 3, 8), (16, true, None));
}

/// A companion setting the run's operator already has is not part of the change: 10.0's
/// first lead read "Set `layers.retry.jitter = on`, `layers.concurrent_limit.http = 8`" for
/// a run with jitter on.
#[test]
fn a_setting_the_operator_already_has_is_not_a_change() {
    let mut run = crate::report::fixture::run();
    let f = Finding {
        code: "throttling".into(),
        remedy: crate::analysis::findings::remedy("throttling", None),
        ..Default::default()
    };
    let jitter = |c: &Change| c.fixed.iter().any(|(p, _)| p == "layers.retry.jitter");
    run.report
        .spec
        .profile
        .operator
        .set("layers.retry.jitter", "off")
        .unwrap();
    assert!(jitter(&remedy_change(&run, &f).unwrap()));
    run.report
        .spec
        .profile
        .operator
        .set("layers.retry.jitter", "on")
        .unwrap();
    let c = remedy_change(&run, &f).unwrap();
    assert!(!jitter(&c), "{:?}", c.fixed);
    assert_eq!(
        c.sized.as_ref().unwrap().path,
        "layers.concurrent_limit.http"
    );
}

/// B1: `hung_requests` on an operator without a RetryLayer proves the timeout with a retry
/// to re-issue what it cuts, as its remedy says; with one, the operator's own retry stays.
#[test]
fn a_hung_request_remedy_brings_a_retry_when_the_operator_has_none() {
    let mut run = crate::report::fixture::run();
    let f = Finding {
        code: "hung_requests".into(),
        remedy: crate::analysis::findings::remedy("hung_requests", None),
        ..Default::default()
    };
    run.report.spec.profile.operator.layers.retry = None;
    let c = remedy_change(&run, &f).unwrap();
    assert!(
        c.fixed
            .iter()
            .any(|(p, v)| p == "layers.retry" && v == "on"),
        "{:?}",
        c.fixed
    );
    assert_eq!(c.sized.as_ref().unwrap().path, "layers.timeout.io");
    run.report.spec.profile.operator.layers.retry = Some(Default::default());
    let c = remedy_change(&run, &f).unwrap();
    assert!(
        c.fixed.iter().all(|(p, _)| p != "layers.retry"),
        "{:?}",
        c.fixed
    );
}

/// A timeout that cut requests the service was still answering is raised: from four
/// times the one that fired, never to it or below.
#[test]
fn a_short_timeout_is_sized_up_from_itself() {
    let mut run = crate::report::fixture::run();
    let f = Finding {
        code: "errors".into(),
        remedy: crate::analysis::findings::remedy("errors", Some("timeout_io")),
        ..Default::default()
    };
    run.report
        .spec
        .profile
        .operator
        .set("layers.timeout.io", "40ms")
        .unwrap();
    let c = remedy_change(&run, &f).unwrap();
    let s = c.sized.unwrap();
    assert_eq!(s.path, "layers.timeout.io");
    assert_eq!(s.start, 160);
    assert!(
        matches!(s.domain, Domain::Millis { min: 41, .. }),
        "{:?}",
        s.domain
    );
}

/// Retries that ran out are given more attempts; an operator without retries gets them.
#[test]
fn transient_failures_that_reach_the_application_get_retries() {
    let mut run = crate::report::fixture::run();
    let f = |v| Finding {
        code: "errors".into(),
        remedy: crate::analysis::findings::remedy("errors", Some(v)),
        ..Default::default()
    };
    run.report
        .spec
        .profile
        .operator
        .set("layers.retry.max_times", "1")
        .unwrap();
    let s = remedy_change(&run, &f("exhausted")).unwrap().sized.unwrap();
    assert_eq!((s.path.as_str(), s.start), ("layers.retry.max_times", 3));
    assert!(
        matches!(s.domain, Domain::Count { min: 2, .. }),
        "{:?}",
        s.domain
    );
    run.report.spec.profile.operator.layers.retry = None;
    let c = remedy_change(&run, &f("no_retry")).unwrap();
    assert_eq!(c.fixed, vec![("layers.retry".to_owned(), "on".to_owned())]);
    assert!(c.sized.is_none());
}

/// The stragglers' remedy on a run that already carries `tail_cut` is the layer's default
/// deadline: `on` kept the run's own table, so the trial proved nothing (9.11 A2).
#[test]
fn a_loose_tail_cut_is_proved_against_the_defaults() {
    let mut run = crate::report::fixture::run();
    let f = Finding {
        code: "tail_stragglers".into(),
        remedy: crate::analysis::findings::remedy("tail_stragglers", None),
        ..Default::default()
    };
    let loose: crate::operator::TailCut = toml::from_str("min_deadline = \"1s\"").unwrap();
    run.report.spec.profile.operator.layers.tail_cut = Some(loose);
    let c = remedy_change(&run, &f).unwrap();
    assert!(
        c.fixed
            .iter()
            .any(|(p, v)| p == "layers.tail_cut.min_deadline" && v == "50ms"),
        "{:?}",
        c.fixed
    );
    assert!(
        c.fixed.iter().all(|(p, _)| p != "layers.tail_cut"),
        "{:?}",
        c.fixed
    );
    // Unconfigured, the remedy switches the layer on.
    run.report.spec.profile.operator.layers.tail_cut = None;
    let c = remedy_change(&run, &f).unwrap();
    assert!(
        c.fixed
            .iter()
            .any(|(p, v)| p == "layers.tail_cut" && v == "on")
    );
}

/// The decision shows the cost side (9.4): a change that sends twice the requests per
/// operation and transfers three times the bytes says so beside its latency.
#[test]
fn secondary_metrics_show_the_cost_side() {
    use TrialKind::{Baseline, Candidate};
    let mk = |kind, pair: u64, requests: u64, backend: u64| ProveTrial {
        kind,
        pair: Some(pair),
        requests_count: requests,
        backend_bytes: backend,
        logical_bytes: 1000,
        ..trial(300.0, 50.0, true)
    };
    let a = [mk(Baseline, 0, 100, 1000), mk(Baseline, 1, 102, 1010)];
    let b = [mk(Candidate, 0, 200, 3000), mk(Candidate, 1, 204, 3030)];
    let (a, b): (Vec<&ProveTrial>, Vec<&ProveTrial>) = (a.iter().collect(), b.iter().collect());
    let sec = secondary(ProveObjective::P99, &a, &b, &[false, true], 2);
    let get = |m: &str| sec.iter().find(|x| x.metric == m).unwrap().change.estimate;
    assert!((get("requests_per_op") - 1.0).abs() < 1e-9);
    assert!((get("backend_bytes_per_logical_byte") - 2.0).abs() < 1e-9);
    // Results of 9.3 carry no bytes: no bytes row, rather than a made-up one.
    let old = [trial(300.0, 50.0, true)];
    let old: Vec<&ProveTrial> = old.iter().collect();
    let sec = secondary(ProveObjective::P99, &old, &old, &[false], 1);
    assert!(
        sec.iter()
            .all(|x| x.metric != "backend_bytes_per_logical_byte")
    );
}

/// S7: a value best at its start (a 20 ms retry backoff) was sized 20 → 40 → 28 → 33 ms,
/// every step after the first worse than 20. The first step up that does no better ends
/// the climb, and the search looks below the start instead.
#[tokio::test]
async fn sizing_stops_when_the_first_step_up_is_worse() {
    struct F(fn(u64) -> f64, Vec<u64>);
    impl Measure for F {
        async fn measure(&mut self, v: u64) -> Result<Option<ProveTrial>> {
            self.1.push(v);
            Ok(Some(trial((self.0)(v), 10.0, true)))
        }
    }
    let d = Domain::Millis { min: 20, max: 500 };
    // Goodput falls as the backoff grows: the best is the smallest value.
    let goodput = |v: u64| 1000.0 / (1.0 + v as f64 / 100.0);
    let mut f = F(goodput, Vec::new());
    let got = search(d, 20, ProveObjective::Goodput, 8, &mut f).await;
    assert_eq!(got.unwrap(), (20, true));
    assert_eq!(f.1, [20, 40]);
    // From a start above the best, it descends while smaller values do better.
    let mut f = F(goodput, Vec::new());
    let got = search(d, 80, ProveObjective::Goodput, 8, &mut f).await;
    assert_eq!(got.unwrap(), (20, true));
    assert_eq!(f.1, [80, 160, 40, 20]);
    // A value that keeps improving still climbs, then bisects below the worse step.
    let mut f = F(|v| 1000.0 - 5.0 * (v as f64 - 100.0).abs(), Vec::new());
    let (v, _) = search(d, 20, ProveObjective::Goodput, 8, &mut f)
        .await
        .unwrap();
    assert_eq!(&f.1[..4], [20, 40, 80, 160]);
    assert!((80..=126).contains(&v), "{v}: {:?}", f.1);
}

fn ab(kind: TrialKind, pair: u64, goodput: f64, ops: u64) -> ProveTrial {
    ProveTrial {
        kind,
        pair: Some(pair),
        ops_count: ops,
        censored_ops_count: 0,
        ..trial(goodput, 10.0, true)
    }
}

/// The order of a stored pair is the order its trials ran in, so a stored result gives
/// the test the pairs the prove gave it.
#[test]
fn stored_trials_give_back_the_pairs_and_their_order() {
    use TrialKind::{Baseline, Candidate};
    let trials = vec![
        trial(50.0, 10.0, true), // sizing
        ab(Baseline, 0, 100.0, 900),
        ab(Candidate, 0, 120.0, 1000),
        ab(Candidate, 1, 121.0, 1000),
        ab(Baseline, 1, 101.0, 800),
        // The budget ended before this candidate's baseline ran.
        ab(Candidate, 2, 119.0, 1000),
    ];
    let pairs = ab_pairs(ProveObjective::Goodput, &trials);
    assert_eq!(
        pairs,
        [
            AbPair {
                baseline: 100.0,
                candidate: 120.0,
                ops_count: 900,
                resolution: 0.0,
                candidate_first: false
            },
            AbPair {
                baseline: 101.0,
                candidate: 121.0,
                ops_count: 800,
                resolution: 0.0,
                candidate_first: true
            },
        ]
    );
    assert_eq!(ab_pairs(ProveObjective::P99, &trials)[0].baseline, 10.0);
}

/// A trial that ended throttled is followed by a cool-down taken from what it saw; one
/// that was not is followed by none.
#[test]
fn a_throttled_trial_is_followed_by_a_bounded_cool_down() {
    let ms = Duration::from_millis;
    // Not throttled: the next trial starts at once.
    assert_eq!(cool_down(0, 0, ms(300)), Duration::ZERO);
    // Throttled, no Retry-After: twice the warm-up, within 250 ms .. 2 s.
    assert_eq!(cool_down(1, 0, ms(300)), ms(600));
    assert_eq!(cool_down(4000, 0, ms(300)), ms(600), "not by how much");
    assert_eq!(cool_down(1, 0, ms(100)), ms(250));
    assert_eq!(cool_down(1, 0, TAIL_CUT_WARMUP), ms(2000));
    // The service named a wait: at least that, and never more than 5 s.
    assert_eq!(cool_down(1, 1500, ms(300)), ms(1500));
    assert_eq!(cool_down(1, 100, ms(300)), ms(600));
    assert_eq!(cool_down(1, 60_000, ms(300)), ms(5000));
    // A Retry-After alone (a redirect or 5xx that asked to wait) counts too.
    assert_eq!(cool_down(0, 1000, ms(300)), ms(1000));
}

/// The cool-down is waited out, and Ctrl-C ends it instead (no wall-clock race: a wait
/// that is cancelled never ends by itself within the test).
#[tokio::test]
async fn the_cool_down_can_be_interrupted() {
    let cancel = Cancel::new();
    assert!(sleep_unless_cancelled(Duration::from_millis(1), &cancel).await);
    let waiter = {
        let cancel = cancel.clone();
        tokio::spawn(
            async move { sleep_unless_cancelled(Duration::from_secs(3600), &cancel).await },
        )
    };
    cancel.cancel();
    assert!(!waiter.await.unwrap());
}

/// A saved proof says what to run next: the saved file on the run's workload, then the two
/// compared (9.11 B3).
#[test]
fn a_saved_proof_names_its_next_step() {
    let mut o = output(4, ProveVerdict::Improved);
    o.saved_to = Some("op.toml".into());
    o.run_command = Some("oprobe run op.toml -c 16 -d 2s".into());
    let text = o.render(false);
    assert!(
        text.contains("next: oprobe run op.toml -c 16 -d 2s")
            && text.contains(&format!("oprobe show {} last", o.run_id)),
        "{text}"
    );
}

/// 11.1 U3: a proof that is not saved names its next step in the text as the JSON does —
/// the changed operator on the run's workload — and how to keep it (`--save`): this very
/// proof, no trial again (18.4). A trade-off is not saved (`--save` writes an improvement).
#[test]
fn an_unsaved_proof_names_its_next_step_and_save() {
    crate::report::style::set(false);
    let mut o = output(4, ProveVerdict::Improved);
    o.run_command =
        Some("oprobe run lab://demo -c 16 --set layers.concurrent_limit.http=24".into());
    let next = o.next();
    let text = o.render(false);
    assert!(text.contains(&format!("next: {}", next[0].cli)), "{text}");
    assert_eq!(
        next[1].cli,
        format!("oprobe prove {} --save op.toml", o.prove_id)
    );
    assert!(text.contains(&format!("save: {}", next[1].cli)), "{text}");
    assert_eq!(next.last().unwrap().title, "its trials");
    o.verdict = ProveVerdict::TradeOff;
    let text = o.render(false);
    assert!(text.contains("next: oprobe run lab://demo"), "{text}");
    assert!(!text.contains("--save"), "{text}");
    assert!(o.next().iter().all(|n| !n.cli.contains("--save")));
    // The result does not hold a secret's value: nothing to save it from.
    let mut w = output(4, ProveVerdict::Improved);
    w.change = vec!["options.secret_access_key=<redacted>".into()];
    assert!(w.next().iter().all(|n| !n.cli.contains("--save")));
}

/// 11.1 U7: an inconclusive proof at the most pairs leads to the same proof with the longer
/// trials its takeaway names, in the text and in `next`.
#[test]
fn an_inconclusive_proof_leads_to_longer_trials() {
    crate::report::style::set(false);
    let mut o = output(12, ProveVerdict::Inconclusive);
    o.longer_trials = Some("oprobe prove r throttling --trial 14s".into());
    let next = o.next();
    assert_eq!(next[0].cli, "oprobe prove r throttling --trial 14s");
    assert!(
        o.render(false)
            .contains("next: oprobe prove r throttling --trial 14s"),
        "{}",
        o.render(false)
    );
}

/// 18.3: the printed change is ready to paste: its imports, the layer order and the crates it
/// needs; after a replay, the layers keep telling the application's trace of retries and hits.
/// The whole operator is `--detail`'s.
#[test]
fn a_proven_change_is_ready_to_paste() {
    crate::report::style::set(false);
    let a = OperatorSpec::from_url("s3://b/x");
    let mut b = a.clone();
    for (k, v) in [
        ("layers.cache", "on"),
        ("layers.tail_cut", "on"),
        ("layers.retry.jitter", "on"),
    ] {
        b.set(k, v).unwrap();
    }
    let mut o = output(4, ProveVerdict::Improved);
    o.diff = crate::operator::diff::diff(&a, &b);
    let brief = o.render(false);
    for said in [
        "use foyer::HybridCacheBuilder;\n",
        "use opendal::layers::{CacheLayer, RetryLayer, TailCutLayer};\n",
        "in this order: TimeoutLayer, TailCutLayer, RetryLayer, CacheLayer\n",
        "Cargo.toml: opendal features \"layers-cache\", \"services-foyer\", \"layers-tail-cut\"; foyer",
    ] {
        assert!(brief.contains(said), "no `{said}` in\n{brief}");
    }
    assert!(!brief.contains("handle."), "{brief}");
    assert!(!brief.contains("fn build_operator"), "{brief}");
    assert!(o.render(true).contains("async fn build_operator"));
    o.diff = o.diff.traced();
    let brief = o.render(false);
    for said in [
        "RetryLayer::new().with_jitter().with_notify(handle.retry_notify())\n",
        "// then .layer(handle.cache_layer())",
        "in this order: oprobe-trace's layer first, then TimeoutLayer",
    ] {
        assert!(brief.contains(said), "no `{said}` in\n{brief}");
    }
    let whole = o.render(true);
    assert!(
        whole.contains("// With oprobe-trace: RetryLayer::"),
        "{whole}"
    );
    // The trace layer would replace a client installed before it.
    let mut b = a.clone();
    b.set("http.version", "h2").unwrap();
    let client = crate::operator::diff::diff(&a, &b).traced().rust;
    assert!(client.contains("keep_http_transport(true)"), "{client}");
}

fn output(pairs: u64, verdict: ProveVerdict) -> ProveOutput {
    let a = OperatorSpec::from_url("s3://b/x");
    let mut b = a.clone();
    b.set("layers.concurrent_limit.http", "24").unwrap();
    ProveOutput {
        detail: false,
        others: Vec::new(),
        longer_trials: None,
        schema: PROVE_SCHEMA.to_owned(),
        prove_id: "p".into(),
        run_id: "r".into(),
        operator_ref: "lab://demo".into(),
        operator: b.redacted(),
        environment: "lab://demo (local lab)".into(),
        finding: Some("throttling".into()),
        change: vec!["layers.concurrent_limit.http=24".into()],
        sizing: None,
        objective: ProveObjective::Goodput,
        verdict,
        objective_delta: Interval {
            estimate: 0.3,
            low: 0.2,
            high: 0.4,
        },
        noise_floor_ratio: 0.02,
        pairs_count: pairs,
        pairs_max_count: 6,
        max_throttle_ratio: 0.001,
        secondary: Vec::new(),
        trials: Vec::new(),
        stages: Vec::new(),
        steps: Vec::new(),
        proof_step: None,
        interrupted: false,
        diff: crate::operator::diff::diff(&a, &b),
        budget_exceeded: pairs == 0,
        saved_to: None,
        run_command: None,
        notes: vec!["the budget ran out before one pair of trials could run".into()],
        lead: String::new(),
        settings: Vec::new(),
    }
}

/// 18.4: a run without a RetryLayer named `layers.retry` as its remedy, and `prove` refused the
/// run because its operations failed.
#[test]
fn what_ends_the_failures_is_proved_on_the_failures() {
    let mut run = crate::analysis::simulate::tests::straggler_run();
    run.report.run.window_s = 5.0;
    run.report.spec.profile.operator.layers.retry = None;
    let n = run.ops.len() as u64;
    for (o, q) in run.ops.iter_mut().zip(&mut run.reqs).step_by(10) {
        (o.ok, q.status) = (false, 500);
    }
    let r = &mut run.report;
    (r.summary.ops, r.summary.failed_ops) = (n, n / 10);
    r.resilience.server_errors = n / 10;
    r.resilience.error_classes = [("server_error".to_owned(), n / 10)].into();
    run.report.findings = crate::analysis::findings::derive(&run);
    let f = &run.report.findings;
    assert_eq!(f[0].remedy.path.as_deref(), Some("layers.retry"), "{f:#?}");
    assert!(f[0].remedy.next.as_deref().unwrap().contains("prove"));
    assert_eq!(f[1].code, "invalid_run", "{f:#?}");
    refuse_unjudged(&run).unwrap();
    assert_eq!(
        ProveObjective::of(&run.report, "errors"),
        ProveObjective::Failures
    );
    // Cut short before a second of it, nothing of it is judged.
    let mut short = run.clone();
    short.report.run.window_s = 0.5;
    crate::model::build::mark_partial(&mut short, crate::model::PartialReason::Interrupted);
    assert!(refuse_unjudged(&short).is_err());
    // What no retry repeats is not ended by one.
    run.report.resilience.server_errors = 0;
    run.report.resilience.error_classes = [("permission_denied".to_owned(), n / 10)].into();
    run.reqs
        .iter_mut()
        .filter(|q| q.status == 500)
        .for_each(|q| q.status = 403);
    run.report.findings = crate::analysis::findings::derive(&run);
    assert!(refuse_unjudged(&run).is_err());

    // Three pairs, 6 % against nothing: proven, whatever the wait for a retry costs.
    let t = |kind, pair, failed: f64, goodput| ProveTrial {
        kind,
        pair: Some(pair),
        ops_count: 500,
        error_ratio: failed / 500.0,
        goodput_ops_per_s: goodput,
        ..trial(goodput, 10.0, true)
    };
    let mut test = AbTest::new(ProveObjective::Failures.higher_is_better(), 3, 12);
    for (i, k) in [30.0, 26.0, 33.0].into_iter().enumerate() {
        let (a, b) = (
            t(TrialKind::Baseline, i as u64, k, 500.0),
            t(TrialKind::Candidate, i as u64, 0.0, 400.0),
        );
        test.push(ab_pair(ProveObjective::Failures, &a, &b, i == 1));
    }
    assert_eq!(test.verdict(), AbVerdict::Improved, "{:?}", test.interval());

    // Two that fail alike, 300 proofs of up to 12 pairs: as seldom told apart as any (5 %, and
    // what chance adds to 300).
    let mut rng = crate::analysis::stats::Rng::new(0x185);
    let mut told = 0;
    for _ in 0..300 {
        let mut test = AbTest::new(false, 3, 12);
        for i in 0..12u64 {
            let mut side = |kind| {
                let failed = (0..300).filter(|_| rng.index(100) < 2).count() as f64;
                ProveTrial {
                    ops_count: 300,
                    error_ratio: failed / 300.0,
                    ..t(kind, i, 0.0, 1.0)
                }
            };
            let (a, b) = (side(TrialKind::Baseline), side(TrialKind::Candidate));
            let pair = ab_pair(ProveObjective::Failures, &a, &b, candidate_first(7, i));
            if test.push(pair) != AbDecision::Continue {
                break;
            }
        }
        told += u32::from(test.verdict() != AbVerdict::Inconclusive);
    }
    assert!(told <= 25, "{told} of 300 told apart");
}

/// 18.4 shortened the first backoff to 20 ms and said nothing of the outages the retries then no
/// longer outlast, nor of a change that sent twelve times the requests.
#[test]
fn a_proven_change_says_what_it_costs() {
    let op = |edits: &[&str]| {
        let mut o = OperatorSpec::from_url("s3://b");
        let edits: Vec<(String, String)> = (edits.iter())
            .filter_map(|e| e.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        o.apply_edits(&edits).unwrap();
        o
    };
    let (default, short) = (op(&[]), op(&["layers.retry.min_delay=20ms"]));
    let sent = |low: f64, estimate: f64| SecondaryMetric {
        metric: "requests_per_op".into(),
        baseline: 1.0,
        candidate: 1.0 + estimate,
        change: Interval {
            estimate,
            low,
            high: estimate * 1.1,
        },
    };
    let c = costs(&default, &short, &[sent(0.01, 0.02)]);
    assert_eq!(c.len(), 1, "{c:?}");
    assert!(
        c[0].contains("outlast 140ms without the service, 7.00s before"),
        "{c:?}"
    );
    assert!(costs(&short, &default, &[]).is_empty());
    let more = op(&["layers.retry.min_delay=20ms", "layers.retry.max_times=9"]);
    assert!(costs(&default, &more, &[]).is_empty(), "{:?}", more.layers);
    let c = costs(&op(&["layers.retry=off"]), &short, &[]);
    assert!(c[0].contains("with OpenDAL's defaults"), "{c:?}");
    let c = costs(&default, &default, &[sent(10.0, 11.0)]);
    assert!(c[0].contains("12.0× the requests per operation"), "{c:?}");
}

/// 18.4 proved a `CacheLayer` for an application on OpenDAL 0.59, which has none, and printed a
/// tail cut that iceberg-rust then built anew for each file, where it cut nothing.
#[test]
fn a_change_is_for_the_applications_opendal_and_says_what_to_share() {
    let a = OperatorSpec::from_url("s3://b");
    let with = |k: &str, v: &str| {
        let mut o = a.clone();
        o.apply_edits(&[(k.to_owned(), v.to_owned())]).unwrap();
        o
    };
    let cut = with("layers.tail_cut", "on");
    let cache = with("layers.cache.memory", "64MiB");
    assert!(older_opendal("0.59", &a, &cut)[0].contains("first 10 s"));
    assert!(older_opendal("0.59", &a, &cache)[0].contains("has no CacheLayer"));
    assert!(older_opendal("0.59", &cut, &cut).is_empty());
    let d = |b: &OperatorSpec, v: Option<&str>| {
        crate::operator::diff::diff(&a, b).for_opendal(v.map(str::to_owned))
    };
    let shared = d(&cut, None).shared_layers().unwrap();
    assert!(
        shared.contains("TailCutLayer holds the latencies"),
        "{shared}"
    );
    assert_eq!(
        d(&with("layers.retry.max_times", "9"), None).shared_layers(),
        None
    );
    assert!(d(&cut, Some("0.59")).options.is_empty(), "0.60's");
    assert!(!d(&cut, Some("0.60")).options.is_empty());
    let client = with("http.version", "h1");
    let needs = d(&client, Some("0.59")).rust_needs().unwrap();
    assert!(
        needs.contains("opendal-http-transport-reqwest = \"0.59\""),
        "{needs}"
    );
}

/// 6.3.0 proved a run interrupted after 4 s while it suppressed its findings. A run that
/// cannot be judged (here: Ctrl-C before a second of the window) is refused.
#[test]
fn prove_refuses_a_run_that_cannot_be_judged() {
    let mut run = crate::analysis::simulate::tests::straggler_run();
    run.report.run.window_s = 5.0;
    run.report.spec.operator_ref = "lab://demo".into();
    refuse_unjudged(&run).unwrap();
    // Ctrl-C before a second of the window (a longer one is judged).
    run.report.run.window_s = 0.8;
    crate::model::build::mark_partial(&mut run, crate::model::PartialReason::Interrupted);
    let e = refuse_unjudged(&run).unwrap_err();
    let b = crate::errors::classify(&e, "s3");
    assert_eq!(b.code, ErrorCode::UsageInvalidArgument);
    assert!(
        b.message.contains("cannot be judged") && b.message.contains("interrupted"),
        "{}",
        b.message
    );
    assert!(!b.message.ends_with('.'), "{}", b.message);
    // The run's whole command (9.2 printed `oprobe run lab://demo`: the operator alone).
    let hint = b.hint.unwrap();
    assert_eq!(
        hint,
        format!(
            "profile the operator again until the run completes: {}",
            run.report.spec.command()
        )
    );
    assert!(hint.contains("oprobe run lab://demo "), "{hint}");
}

/// K1-2: an interrupted run against a local endpoint (`s3://bench/x --set
/// options.endpoint=http://127.0.0.1:9000`) was hinted as `oprobe run s3://bench/x`: the
/// real service, with ambient credentials. The hint is the run's whole command.
#[test]
fn the_hint_after_an_unjudged_run_keeps_its_endpoint() {
    let mut run = crate::analysis::simulate::tests::straggler_run();
    run.report.run.window_s = 0.8;
    let mut profile = run.report.spec.resolved_profile();
    profile.operator = OperatorSpec::from_url("s3://bench/x");
    profile
        .operator
        .set("options.endpoint", "http://127.0.0.1:9000")
        .unwrap();
    run.report.spec = crate::model::RunSpec::new(&profile, "s3://bench/x");
    crate::model::build::mark_partial(&mut run, crate::model::PartialReason::Interrupted);
    let e = refuse_unjudged(&run).unwrap_err();
    let hint = crate::errors::classify(&e, "s3").hint.unwrap();
    assert!(
        hint.contains("oprobe run s3://bench/x")
            && hint.contains("--set options.endpoint=http://127.0.0.1:9000"),
        "{hint}"
    );
}

/// Random 503s that follow no load (`lab://noisy`), with OpenDAL's 1 s backoff against
/// 20 ms: CI counted 3, 2 and 3 throttles in the baseline's 584 requests (1.37 %) and 68
/// in the candidate's 2 251 (3.02 %), where both average 3 % over a dozen proves. That is
/// z = 2.2: one-sided z > 2 overturns about one decided verdict in 40 by chance alone.
#[test]
fn a_throttled_share_apart_by_chance_does_not_overturn_a_verdict() {
    let t = |kind: TrialKind, requests: u64, throttled: u64| ProveTrial {
        kind,
        pair: Some(0),
        requests_count: requests,
        throttled_count: throttled,
        throttled_request_ratio: throttled as f64 / requests as f64,
        ..trial(10.0, 5.0, true)
    };
    let a = [
        t(TrialKind::Baseline, 166, 3),
        t(TrialKind::Baseline, 188, 2),
        t(TrialKind::Baseline, 230, 3),
    ];
    let b = [
        t(TrialKind::Candidate, 762, 18),
        t(TrialKind::Candidate, 735, 28),
        t(TrialKind::Candidate, 754, 22),
    ];
    let (a, b): (Vec<&ProveTrial>, Vec<&ProveTrial>) = (a.iter().collect(), b.iter().collect());
    assert_eq!(
        throttle_gate(ProveVerdict::Improved, &a, &b, 0.001),
        (ProveVerdict::Improved, None)
    );
}

/// 6.3.0 said "improved" while the candidate throttled 4.36 % against a 0.10 % limit.
#[test]
fn a_candidate_over_max_throttle_is_inconclusive() {
    let b = |requests: u64, throttled: u64| ProveTrial {
        kind: TrialKind::Candidate,
        pair: Some(0),
        requests_count: requests,
        throttled_count: throttled,
        throttled_request_ratio: throttled as f64 / requests as f64,
        ..trial(10.0, 5.0, true)
    };
    let a = [b(1000, 3), b(1000, 3)];
    let a: Vec<&ProveTrial> = a.iter().collect();
    let over = [b(1000, 40), b(1000, 47)];
    let over: Vec<&ProveTrial> = over.iter().collect();
    // C6 (11.1): the gate takes back a gain; a proven regression stays one, with the note.
    for (v, gated) in [
        (ProveVerdict::Improved, ProveVerdict::Inconclusive),
        (ProveVerdict::TradeOff, ProveVerdict::Inconclusive),
        (ProveVerdict::Worse, ProveVerdict::Worse),
    ] {
        let (verdict, note) = throttle_gate(v, &a, &over, 0.001);
        assert_eq!(verdict, gated);
        let note = note.unwrap();
        assert!(
            note.contains("4.35 %") && note.contains("0.30 %") && note.contains("0.10 %"),
            "{note}"
        );
        assert_eq!(
            note.contains("inconclusive"),
            gated == ProveVerdict::Inconclusive,
            "{note}"
        );
    }
    let within = [b(1000, 1), b(1000, 0)];
    let within: Vec<&ProveTrial> = within.iter().collect();
    assert_eq!(
        throttle_gate(ProveVerdict::Improved, &a, &within, 0.001),
        (ProveVerdict::Improved, None)
    );
    // Less throttled than the baseline (a hot key the service still limits): judged on
    // the objective.
    let hot = [b(1000, 280), b(1000, 290)];
    let hot: Vec<&ProveTrial> = hot.iter().collect();
    assert_eq!(
        throttle_gate(ProveVerdict::Improved, &hot, &over, 0.001),
        (ProveVerdict::Improved, None)
    );
    // Service errors that follow no load throttle both alike: a difference within chance,
    // or within the limit, is not the change's doing.
    let noisy_a = [b(1000, 10), b(1000, 9)];
    let noisy_a: Vec<&ProveTrial> = noisy_a.iter().collect();
    let noisy_b = [b(1000, 13), b(1000, 12)];
    let noisy_b: Vec<&ProveTrial> = noisy_b.iter().collect();
    assert_eq!(
        throttle_gate(ProveVerdict::Improved, &noisy_a, &noisy_b, 0.001),
        (ProveVerdict::Improved, None)
    );
    // No candidate ran: nothing to gate.
    assert_eq!(
        throttle_gate(ProveVerdict::Inconclusive, &a, &[], 0.001),
        (ProveVerdict::Inconclusive, None)
    );
}

/// 9.7 E2: the config file's budget is the proof's budget, as `--max-duration` is.
#[test]
fn the_config_budget_paces_the_proof() {
    let req = ProveRequest::default();
    assert_eq!(proof_budget(&req, None).unwrap(), None);
    assert_eq!(
        proof_budget(&req, Some("60s")).unwrap(),
        Some(Duration::from_secs(60))
    );
    let told = ProveRequest {
        budget: Some("2m".into()),
        ..ProveRequest::default()
    };
    assert_eq!(
        proof_budget(&told, Some("60s")).unwrap(),
        Some(Duration::from_secs(120))
    );

    // 9.8: a bad config value is the config file's error, and names its key.
    let e = proof_budget(&req, Some("soon")).unwrap_err();
    let e = e.downcast_ref::<crate::errors::OprobeError>().unwrap();
    assert_eq!(e.code, crate::errors::ErrorCode::ConfigInvalid);
    assert!(
        e.message.contains("[defaults.budgets] max_duration"),
        "{}",
        e.message
    );
}

/// 9.7 P1: without `--objective`, a proof is judged on its finding's own objective, as its
/// `next` command and the app judge it.
#[test]
fn a_proof_is_judged_on_its_findings_objective_unless_told() {
    let req = ProveRequest::default();
    let w = crate::config::WorkloadSpec::default();
    let replay = crate::config::WorkloadSpec {
        replay: Some(crate::replay::ReplaySpec {
            file: "app.oprobe".into(),
            fingerprint: String::new(),
            window: Default::default(),
            undeclared: false,
            opendal: None,
            in_proof: false,
            at: Default::default(),
            plan: Default::default(),
        }),
        ..Default::default()
    };
    assert_eq!(
        objective_of(&req, Some("throttling"), ForRetries::No, &w),
        ProveObjective::P99
    );
    assert_eq!(
        objective_of(&req, Some("rate_limit"), ForRetries::No, &w),
        ProveObjective::P99
    );
    assert_eq!(
        objective_of(&req, Some("tail_stragglers"), ForRetries::No, &w),
        ProveObjective::Goodput
    );
    assert_eq!(
        objective_of(&req, None, ForRetries::No, &w),
        ProveObjective::Goodput
    );
    assert_eq!(
        objective_of(&req, None, ForRetries::No, &replay),
        ProveObjective::P99,
        "a replay's arrivals are given: its goodput cannot rise"
    );
    let told = ProveRequest {
        objective: Some(ProveObjective::Goodput),
        ..ProveRequest::default()
    };
    assert_eq!(
        objective_of(&told, Some("throttling"), ForRetries::No, &w),
        ProveObjective::Goodput
    );
}

/// 9.7 P2, P3: only an improved change prints its diff and is profiled next; a worse or
/// inconclusive one says it was not proven, and its trials are what is left. A saved one
/// is profiled as saved.
#[test]
fn only_a_proven_change_prints_its_diff_and_is_profiled_next() {
    crate::report::style::set(false);
    for verdict in [ProveVerdict::Worse, ProveVerdict::Inconclusive] {
        let o = output(4, verdict);
        let text = o.text();
        assert!(!text.contains("ConcurrentLimitLayer"), "{text}");
        assert!(!text.contains("op.toml"), "{text}");
        assert!(
            text.contains("change not proven: layers.concurrent_limit.http=24"),
            "{text}"
        );
        let next = o.next();
        assert_eq!(next.len(), 1, "{next:?}");
        assert_eq!(next[0].title, "its trials");
    }
    let mut o = output(4, ProveVerdict::Improved);
    assert!(
        o.next()[0]
            .title
            .starts_with("profile the changed operator")
    );
    o.saved_to = Some("op.toml".into());
    o.run_command = Some("oprobe run op.toml".into());
    assert_eq!(o.next()[0].title, "profile the saved operator");
    assert_eq!(o.next()[0].cli, "oprobe run op.toml");
}

/// A judged trial of a pair: `kind` with `goodput` ops/s and a `p99` (ms), censored or not.
fn pair_trial(kind: TrialKind, pair: u64, goodput: f64, p99: f64, censored: bool) -> ProveTrial {
    ProveTrial {
        kind,
        pair: Some(pair),
        value: None,
        run_id: format!("t{pair}{kind:?}"),
        goodput_ops_per_s: goodput,
        p99_ms: p99,
        ops_count: 1000,
        censored_ops_count: u64::from(censored),
        requests_count: 1000,
        throttled_count: 0,
        throttled_request_ratio: 0.0,
        error_ratio: 0.0,
        feasible: true,
        p99_spread_ratio: 0.0,
        backend_bytes: 0,
        stages: Vec::new(),
        units_count: None,
        unit_p50_ms: None,
        p50_ms: None,
        unit_mean_ms: None,
        unit_mean_error_ratio: 0.0,
        logical_bytes: 0,
    }
}

/// The other metric is "unchanged" only when a change that matters is ruled out: an interval
/// that holds 0 and everything else says nothing of it (18.0 called a p99 that fell from 2 s to
/// 55 ms unchanged).
#[test]
fn a_metric_that_cannot_be_told_is_not_called_unchanged() {
    let p99 = |estimate, low, high| {
        other_metric(&SecondaryMetric {
            metric: "p99_ms".into(),
            baseline: 2042.0,
            candidate: 54.9,
            change: Interval {
                estimate,
                low,
                high,
            },
        })
    };
    assert_eq!(
        p99(-0.969, -0.999, 0.032),
        "p99 not settled (2.04s → 54.9ms)"
    );
    assert_eq!(p99(0.02, -0.34, 0.88), "p99 not settled (2.04s → 54.9ms)");
    assert_eq!(p99(0.02, -0.12, 0.15), "p99 unchanged");
    assert_eq!(p99(-0.969, -0.999, -0.7), "p99 -96.9 %");
}

/// 10.0 P2.4: plain words first. One sentence leads the result: the change, the objective
/// from A to B, the other metric, and how sure; the statistics (interval, pairs, noise,
/// sizing, secondary metrics, notes) are the `--detail`.
#[test]
fn one_plain_sentence_leads_the_proof() {
    crate::report::style::set(false);
    let mut o = output(3, ProveVerdict::Improved);
    o.objective = ProveObjective::P99;
    o.change = vec!["layers.concurrent_limit.http=8".into()];
    o.objective_delta = Interval {
        estimate: -0.75,
        low: -0.81,
        high: -0.68,
    };
    o.trials = (0..3)
        .flat_map(|p| {
            [
                pair_trial(TrialKind::Baseline, p, 1180.0, 252.0, true),
                pair_trial(TrialKind::Candidate, p, 1110.0, 64.0, false),
            ]
        })
        .collect();
    o.secondary = vec![SecondaryMetric {
        metric: "goodput_ops_per_s".into(),
        baseline: 1180.0,
        candidate: 1110.0,
        change: Interval {
            estimate: -0.02,
            low: -0.06,
            high: 0.01,
        },
    }];
    o.notes = vec!["a note of the method".into()];
    let text = o.text();
    let lead = text.lines().next().unwrap();
    assert_eq!(
        lead,
        "Set `layers.concurrent_limit.http = 8`: p99 ≥ 252ms → 64.0ms, goodput unchanged, high confidence.",
        "{text}"
    );
    // The statistics are the detail.
    assert!(!text.contains("95 % interval"), "{text}");
    assert!(!text.contains("a note of the method"), "{text}");
    assert!(text.contains("ConcurrentLimitLayer"), "{text}");
    let detail = o.render(true);
    assert!(detail.starts_with(lead), "{detail}");
    assert!(detail.contains("95 % interval [-81.0, -68.0]"), "{detail}");
    assert!(detail.contains("a note of the method"), "{detail}");
    // C1: a forest row per metric, the objective first, each `├──●──┤` on one axis.
    let forest: Vec<&str> = detail
        .lines()
        .skip_while(|l| !l.contains("95 % intervals"))
        .skip(1)
        .take(2)
        .collect();
    assert!(
        forest[0].contains("p99 (objective)") && forest[0].contains('●'),
        "{detail}"
    );
    assert!(forest[1].contains("goodput") && forest[1].contains("[-6.0 %, +1.0 %]"));
    // No change is ruled beside an interval that excludes it (on this axis the goodput's
    // interval is three columns wide: its ends cover zero).
    assert!(forest[0].contains('┊'), "p99 moved: {detail}");
    assert!(
        forest[1].contains('├') && forest[1].contains('┤'),
        "{detail}"
    );

    // A trade-off names its cost; a worse or inconclusive change keeps the operator.
    o.verdict = ProveVerdict::TradeOff;
    o.secondary[0].change = Interval {
        estimate: -0.054,
        low: -0.10,
        high: -0.006,
    };
    let lead = o.lead_sentence();
    assert!(
            lead.starts_with("Set `layers.concurrent_limit.http = 8` if p99 matters more: p99 ≥ 252ms → 64.0ms, but goodput -5.4 %"),
            "{lead}"
        );
    o.verdict = ProveVerdict::Worse;
    assert!(
        o.lead_sentence().starts_with("Keep the current operator: "),
        "{}",
        o.lead_sentence()
    );
    o.verdict = ProveVerdict::Inconclusive;
    assert!(
        o.lead_sentence().starts_with("Not proven: "),
        "{}",
        o.lead_sentence()
    );
    assert!(
        output(0, ProveVerdict::Inconclusive)
            .lead_sentence()
            .starts_with("Not measured: ")
    );
}

/// 10.0 P2.5: the change typed for agents, not a string inside Rust or TOML.
#[test]
fn the_change_is_typed() {
    let s = Setting::of(&[
        "layers.concurrent_limit.http=8".into(),
        "layers.retry.jitter=on".into(),
        "read.gap=1MiB".into(),
        "layers.timeout.io=2.5".into(),
    ]);
    let v: Vec<serde_json::Value> = s.iter().map(|s| s.value.clone()).collect();
    assert_eq!(
        v,
        [
            serde_json::json!(8),
            serde_json::json!(true),
            serde_json::json!("1MiB"),
            serde_json::json!(2.5)
        ]
    );
    assert_eq!(s[0].path, "layers.concurrent_limit.http");
}

#[test]
fn a_proof_with_no_pair_says_not_measured_and_prints_no_diff() {
    crate::report::style::set(false);
    let none = output(0, ProveVerdict::Inconclusive).text();
    assert!(none.starts_with("Not measured: "), "{none}");
    let second = |t: &str| t.lines().nth(1).unwrap_or_default().to_owned();
    let detail = output(0, ProveVerdict::Inconclusive).render(true);
    assert!(
        second(&detail).starts_with("not measured on goodput"),
        "{detail}"
    );
    assert!(!none.contains("ConcurrentLimitLayer"), "{none}");
    assert!(!none.contains("op.toml"), "{none}");
    assert!(none.contains("change not tested: layers.concurrent_limit.http=24"));
    let done = output(4, ProveVerdict::Improved).render(true);
    assert!(
        second(&done).starts_with("improved on goodput: +30.0 %"),
        "{done}"
    );
    assert!(done.contains("4 pairs of trials"), "{done}");
    // The interval says what it is (U5).
    assert!(done.contains("+30.0 %, 95 % interval ["), "{done}");
    assert!(done.contains("ConcurrentLimitLayer"), "{done}");
    assert!(second(&output(4, ProveVerdict::Worse).render(true)).starts_with("worse on goodput"));
}

#[test]
fn the_estimate_covers_the_whole_proof() {
    // 8 sizing trials at most (2 at least), 3–6 pairs, trials of 3 s.
    let e = ProofEstimate::new(
        "oprobe prove r".into(),
        vec!["layers.concurrent_limit.http=24".into()],
        (8, 2),
        (3, 6),
        TrialTimes::even(3.0),
        None,
    );
    assert_eq!((e.trials_min_count, e.trials_max_count), (8, 20));
    assert_eq!((e.eta_min_s, e.eta_max_s), (24.0, 60.0));
    assert_eq!(
        e.line(),
        "8–20 trials (up to 8 sizing, 3–6 pairs of A and B) · ETA 24s – 1m"
    );
    // A long candidate warmup, no sizing, within a budget.
    let e = ProofEstimate::new(
        "oprobe prove r".into(),
        vec!["layers.tail_cut=on".into()],
        (0, 0),
        (3, 6),
        TrialTimes {
            b_first_s: 14.0,
            b_warm_s: 14.0,
            ..TrialTimes::even(3.0)
        },
        Some(Duration::from_secs(90)),
    );
    assert_eq!(e.eta_min_s, 51.0);
    assert_eq!(e.eta_max_s, 90.0);
    assert!(
        e.line().ends_with("ETA 51s – 1m 30s (budget 1m 30s)"),
        "{}",
        e.line()
    );
    // Only the pairs that fit: 5 of 17 s in 90 s (K19: 7.0 planned 6).
    assert_eq!((e.pairs_min_count, e.pairs_max_count), (3, 5));
    assert_eq!(e.trials_max_count, 10);
    assert!(
        e.line().contains("the budget is estimated to fit 10 of 12"),
        "{}",
        e.line()
    );
    // Reusing a warmed TailCutLayer warms only on the first pair: 17 s + 5 × 6 s = 47 s.
    let reused = ProofEstimate::new(
        "oprobe prove r".into(),
        vec!["layers.tail_cut=on".into()],
        (0, 0),
        (3, 6),
        TrialTimes {
            b_first_s: 14.0,
            ..TrialTimes::even(3.0)
        },
        None,
    );
    assert_eq!((reused.eta_min_s, reused.eta_max_s), (29.0, 47.0));
}

/// 7.0.0 planned 6–20 trials under a budget that fits one pair (K19).
#[test]
fn the_estimate_plans_only_what_fits_in_the_budget() {
    let e = ProofEstimate::new(
        "oprobe prove r".into(),
        vec!["layers.concurrent_limit.http=24".into()],
        (8, 2),
        (3, 6),
        TrialTimes::even(3.0),
        Some(Duration::from_secs(12)),
    );
    // 2 sizing trials (6 s), then one pair (6 s): 4 trials at most.
    assert_eq!(e.trials_max_count, 4, "{e:?}");
    assert_eq!(e.pairs_max_count, 1);
    assert!(e.eta_max_s <= 12.0);
    let line = e.line();
    // An estimate, said as one (9.2: "the budget fits 4 of 20, too few pairs to decide (at
    // least 3): raise --max-duration", printed as a fact before a proof that then decided).
    assert!(
        line.contains("the budget is estimated to fit 4 of 20"),
        "{line}"
    );
    assert!(
        line.contains("raise --max-duration if the proof stops short"),
        "{line}"
    );
    assert!(!line.contains("too few pairs to decide"), "{line}");
    // Without a budget, nothing is cut.
    let free = ProofEstimate::new(
        "oprobe prove r".into(),
        vec![],
        (8, 2),
        (3, 6),
        TrialTimes::even(3.0),
        None,
    );
    assert_eq!(free.unbudgeted_trials_max_count, None);
}

/// W6 (11.0): a trial with no measurable objective (NaN goodput, no window) is not a
/// candidate; 10.1 panicked ("the best is within itself").
#[test]
fn the_knee_ignores_a_trial_without_a_measurable_objective() {
    let mut e = BTreeMap::new();
    e.insert(4, trial(400.0, 10.0, true));
    e.insert(8, trial(f64::NAN, f64::NAN, true));
    assert_eq!(knee(&e, ProveObjective::Goodput), (4, true));
    assert_eq!(knee(&e, ProveObjective::P99), (4, true));
    let mut e = BTreeMap::new();
    e.insert(8, trial(f64::NAN, f64::NAN, true));
    assert!(!knee(&e, ProveObjective::Goodput).1);
}

#[test]
fn the_knee_is_the_smallest_value_near_the_best() {
    let mut e = BTreeMap::new();
    e.insert(4, trial(400.0, 10.0, true));
    e.insert(7, trial(700.0, 10.0, true));
    e.insert(8, trial(800.0, 10.0, true));
    e.insert(9, trial(805.0, 11.0, true));
    e.insert(16, trial(300.0, 900.0, false));
    assert_eq!(knee(&e, ProveObjective::Goodput), (8, true));
    // p99: lowest within 3 %.
    assert_eq!(knee(&e, ProveObjective::P99).0, 4);
    // Nothing feasible: the least throttled.
    let mut e = BTreeMap::new();
    e.insert(2, trial(10.0, 10.0, false));
    assert_eq!(knee(&e, ProveObjective::Goodput), (2, false));
}

#[test]
fn domains_step_and_bisect() {
    let d = Domain::Count { min: 1, max: 64 };
    assert_eq!(d.up(1), 2);
    assert_eq!(d.up(40), 64);
    assert_eq!(d.down(1), 1);
    assert_eq!(d.mid(8, 16), Some(12));
    assert_eq!(d.mid(8, 9), None);
    let b = Domain::Bytes {
        min: 1 << 20,
        max: 1 << 30,
    };
    assert_eq!(b.fmt(16 << 20), "16MiB");
    assert!(b.mid(1 << 20, 1 << 21).is_some());
    assert!(b.mid(1 << 20, (1 << 20) + 1000).is_none());
}

#[test]
fn convergence_ends_on_the_verdicts_interval() {
    let a = [100.0, 102.0, 99.0, 101.0, 100.0];
    let b = [120.0, 121.0, 118.0, 122.0, 119.0];
    for obj in [ProveObjective::Goodput, ProveObjective::P99] {
        let pairs: Vec<AbPair> = (0..5)
            .map(|i| AbPair {
                baseline: a[i],
                candidate: b[i],
                ops_count: 10_000,
                resolution: 0.0,
                candidate_first: candidate_first(7, i as u64),
            })
            .collect();
        let c = convergence(obj, &pairs, 6);
        assert_eq!(c.len(), 5);
        // The last point is what the prove's own test says after the same pairs.
        let mut test = AbTest::new(obj.higher_is_better(), 3, 6);
        for p in &pairs {
            test.push(*p);
        }
        let last = c.last().unwrap();
        assert_eq!(last.interval, test.interval());
        assert_eq!(last.noise_floor_ratio, test.noise_floor());
        // More pairs, a narrower interval; +20 % on either objective's own sign.
        let w = |i: &Interval| i.high - i.low;
        assert!(w(&c[4].interval) < w(&c[2].interval));
        assert!(w(&c[2].interval) < w(&c[0].interval));
        assert!(last.interval.low > 0.0, "{last:?}");
        // The interval is the plan's: a longer plan looks more often, so each look is wider.
        let longer = convergence(obj, &pairs, 12);
        assert!(w(&longer[4].interval) > w(&c[4].interval));
    }
    assert!(convergence(ProveObjective::Goodput, &[], 6).is_empty());
}

#[test]
fn an_unpaired_baseline_is_left_out_of_the_secondary_metrics() {
    let ab = |kind, pair, throttled: u64| ProveTrial {
        kind,
        pair: Some(pair),
        throttled_count: throttled,
        throttled_request_ratio: throttled as f64 / 100.0,
        ..trial(100.0, 10.0, true)
    };
    let trials = vec![
        trial(50.0, 10.0, true), // sizing
        ab(TrialKind::Baseline, 0, 0),
        ab(TrialKind::Candidate, 0, 0),
        ab(TrialKind::Baseline, 1, 0),
        ab(TrialKind::Candidate, 1, 0),
        // The budget ended before this baseline's candidate ran.
        ab(TrialKind::Baseline, 2, 90),
    ];
    let a = paired(&trials, TrialKind::Baseline, 2);
    let b = paired(&trials, TrialKind::Candidate, 2);
    assert_eq!((a.len(), b.len()), (2, 2));
    let sec = secondary(ProveObjective::Goodput, &a, &b, &pair_orders(&trials, 2), 2);
    let thr = sec
        .iter()
        .find(|m| m.metric == "throttled_request_ratio")
        .unwrap();
    assert_eq!(thr.baseline, 0.0, "{thr:?}");
}

fn ab_trial(kind: TrialKind, pair: u64, ops: u64, failed: u64, p99: f64) -> ProveTrial {
    ProveTrial {
        kind,
        pair: Some(pair),
        ops_count: ops,
        censored_ops_count: 0,
        requests_count: ops,
        error_ratio: failed as f64 / ops.max(1) as f64,
        goodput_ops_per_s: (ops - failed) as f64 / 2.0,
        ..trial(0.0, p99, true)
    }
}

/// K3-1: `--with layers.timeout.io=200ms --objective p99` lowered the p99 by failing the
/// slow operations, and 9.2 said `improved`; a candidate with no latency at all was
/// "improved by 100 %". The error gate is the throttle gate's twin, on every objective.
#[test]
fn a_candidate_that_fails_its_operations_is_never_improved() {
    use TrialKind::{Baseline, Candidate};
    let a: Vec<ProveTrial> = (0..3)
        .map(|i| ab_trial(Baseline, i, 1000, 2, 900.0))
        .collect();
    let a: Vec<&ProveTrial> = a.iter().collect();
    // Every operation fails, fast: a p99 of 3 ms against 900 ms.
    let all_fail: Vec<ProveTrial> = (0..3)
        .map(|i| ab_trial(Candidate, i, 1000, 1000, 3.0))
        .collect();
    let all_fail: Vec<&ProveTrial> = all_fail.iter().collect();
    // The objective alone calls it improved …
    let mut test = AbTest::new(false, 3, 6);
    for (i, (x, y)) in a.iter().zip(&all_fail).enumerate() {
        test.push(ab_pair(ProveObjective::P99, x, y, i % 2 == 1));
    }
    assert_eq!(test.verdict(), AbVerdict::Improved);
    // … and the gate does not; a proven regression stays one (C6, 11.1).
    for (v, gated) in [
        (ProveVerdict::Improved, ProveVerdict::Inconclusive),
        (ProveVerdict::Worse, ProveVerdict::Worse),
    ] {
        let (verdict, note) = error_gate(v, &a, &all_fail, 0.01);
        assert_eq!(verdict, gated);
        let note = note.unwrap();
        assert!(
            note.contains("failed 100.00 %") && note.contains("0.20 %") && note.contains("1.00 %"),
            "{note}"
        );
    }
    // A fifth of them fail (the timeout case).
    let some: Vec<ProveTrial> = (0..3)
        .map(|i| ab_trial(Candidate, i, 1000, 200, 200.0))
        .collect();
    let some: Vec<&ProveTrial> = some.iter().collect();
    assert_eq!(
        error_gate(ProveVerdict::Improved, &a, &some, 0.01).0,
        ProveVerdict::Inconclusive
    );
    // Failures both operators suffer alike are not the change's doing; nor is a
    // difference within what the run allows, or within chance.
    let noisy_a: Vec<ProveTrial> = (0..3)
        .map(|i| ab_trial(Baseline, i, 1000, 50, 900.0))
        .collect();
    let noisy_a: Vec<&ProveTrial> = noisy_a.iter().collect();
    let noisy_b: Vec<ProveTrial> = (0..3)
        .map(|i| ab_trial(Candidate, i, 1000, 55, 400.0))
        .collect();
    let noisy_b: Vec<&ProveTrial> = noisy_b.iter().collect();
    assert_eq!(
        error_gate(ProveVerdict::Improved, &noisy_a, &noisy_b, 0.01),
        (ProveVerdict::Improved, None)
    );
    let few: Vec<ProveTrial> = (0..3)
        .map(|i| ab_trial(Candidate, i, 1000, 8, 400.0))
        .collect();
    let few: Vec<&ProveTrial> = few.iter().collect();
    assert_eq!(
        error_gate(ProveVerdict::Improved, &a, &few, 0.01),
        (ProveVerdict::Improved, None)
    );
    assert_eq!(
        error_gate(ProveVerdict::Improved, &a, &[], 0.01),
        (ProveVerdict::Improved, None)
    );
    // A trial with nothing to compare makes no pair: stored results give the same pairs.
    let none = [
        ab_trial(Baseline, 0, 1000, 0, 900.0),
        ab_trial(Candidate, 0, 1000, 1000, 0.0),
    ];
    assert!(ab_pairs(ProveObjective::P99, &none).is_empty());
    assert!(ab_pairs(ProveObjective::Goodput, &none).is_empty());
}

/// K3-2, the review's first case (`lab://hotkey`: "23–45 s" for a proof of 54 s): the
/// base run was throttled, so every trial is followed by a cool-down. 9.2's model did not
/// know. (Its retry tail is no trial's since trials stop at their window: W12.)
#[test]
fn the_estimate_learns_the_cool_downs_from_the_base_run() {
    let ms = Duration::from_millis;
    // A 10 s window after 1 s of warm-up; the last operation ended 12 s in; the run took
    // 15 s in all by its stamps (whole seconds: at least 14); throttled, no Retry-After.
    let base = BaseTiming::learn(Some(15.0), 1.0, 10.0, 12.0, cool_down(40, 0, ms(300)));
    assert_eq!(
        base,
        BaseTiming {
            overhead_s: Some(1.0),
            tail_s: 2.0,
            cool_s: 0.6
        }
    );
    // A trial with its own dataset: 0.3 s warm-up, 2 s window, 1 s around them.
    let trial_s = base.trial_s(0.3, 2.0, 0.9, false);
    assert!((trial_s - 3.3).abs() < 1e-9, "{trial_s}");
    let times = TrialTimes {
        cool_s: base.cool_s,
        ..TrialTimes::even(trial_s)
    };
    let e = ProofEstimate::new("oprobe prove r".into(), vec![], (0, 0), (3, 6), times, None);
    // 9.2: 3–6 pairs of two 3.2 s trials (the model: 2.3 s + 0.9 s), 19–38 s.
    let old = ProofEstimate::new(
        "oprobe prove r".into(),
        vec![],
        (0, 0),
        (3, 6),
        TrialTimes::even(2.3 + 0.9),
        None,
    );
    assert!((old.eta_max_s - 38.4).abs() < 1e-9, "{old:?}");
    // Now: the least is three pairs with a cool-down after each baseline, the most six
    // pairs with one after every trial.
    assert!(
        (e.eta_min_s - 3.0 * (2.0 * 3.3 + 0.6)).abs() < 1e-9,
        "{e:?}"
    );
    assert!(
        (e.eta_max_s - 6.0 * (2.0 * 3.3 + 1.2)).abs() < 1e-9,
        "{e:?}"
    );
    assert!(e.eta_min_s > old.eta_min_s && e.eta_max_s > old.eta_max_s);
    // A run that was not throttled owes no cool-down, and one with no tail has none.
    let calm = BaseTiming::learn(Some(11.0), 1.0, 10.0, 9.99, cool_down(0, 0, ms(300)));
    assert_eq!(
        (calm.tail_s, calm.cool_s, calm.overhead_s),
        (0.0, 0.0, Some(0.0))
    );
}

/// W12 (11.0): `lab://throttle`'s base run drained 4 s of retries past its window and
/// spent 5 s around it (saving, analysis); its trials stop at their window (censored) and
/// read one shared dataset, so each took ~1.5 s. 10.1 charged every trial both (10.3 s):
/// "ETA 1m 25s – 6m 2s" for a proof that took 17 s.
#[test]
fn a_trial_that_shares_the_dataset_is_its_warmup_window_and_half_a_second() {
    let base = BaseTiming::learn(
        Some(22.0),
        2.0,
        10.0,
        14.04,
        cool_down(400, 0, Duration::from_millis(300)),
    );
    let shared = base.trial_s(0.3, 1.0, 3.7, true);
    assert!((shared - 1.8).abs() < 1e-9, "{shared}");
    // A trial with its own dataset (persisted, kept) pays the run's overhead, not its tail.
    let own = base.trial_s(0.3, 1.0, 3.7, false);
    assert!(
        (own - (1.3 + base.overhead_s.unwrap())).abs() < 1e-9,
        "{own}"
    );
    let times = TrialTimes {
        cool_s: base.cool_s,
        ..TrialTimes::even(shared)
    };
    let e = ProofEstimate::new(
        "oprobe prove r".into(),
        vec![],
        (8, 2),
        (3, 12),
        times,
        None,
    );
    // The 17 s it took is within the estimate.
    assert!(e.eta_min_s <= 17.0 && 17.0 <= e.eta_max_s, "{e:?}");
}

/// K3-2, the second case (a fast lab): 9.2's model charged every trial a dataset upload
/// and a cleanup that took no time, planned one pair in the budget, printed "too few
/// pairs to decide: raise --max-duration" — and the proof decided.
#[test]
fn the_estimate_does_not_overcharge_a_fast_target() {
    let budget = Some(Duration::from_secs(16));
    // The plan's model: 1.6 s around a 2.3 s trial.
    let model_overhead_s = 1.6;
    let unlearned = BaseTiming::default().trial_s(0.3, 2.0, model_overhead_s, false);
    assert!((unlearned - 3.9).abs() < 1e-9);
    let old = ProofEstimate::new(
        "oprobe prove r".into(),
        vec![],
        (0, 0),
        (3, 6),
        TrialTimes::even(unlearned),
        budget,
    );
    assert_eq!(old.pairs_max_count, 2, "{old:?}");
    // The base run: 8.3 s of warm-up and window, 9 s between its stamps, nothing draining.
    let base = BaseTiming::learn(Some(9.0), 0.3, 8.0, 7.9, Duration::ZERO);
    let trial_s = base.trial_s(0.3, 2.0, model_overhead_s, false);
    assert!((trial_s - 2.3).abs() < 1e-9, "{trial_s}");
    let e = ProofEstimate::new(
        "oprobe prove r".into(),
        vec![],
        (0, 0),
        (3, 6),
        TrialTimes::even(trial_s),
        budget,
    );
    assert_eq!((e.pairs_min_count, e.pairs_max_count), (3, 3), "{e:?}");
    assert!(!e.line().contains("raise --max-duration"), "{}", e.line());
    // A run that began and ended within one second (stamps 0 s apart) is still read.
    let short = BaseTiming::learn(Some(0.0), 0.0, 0.3, 0.3005, Duration::ZERO);
    assert_eq!(short.overhead_s, Some(0.0));
    assert!((short.trial_s(0.1, 0.3, model_overhead_s, false) - 0.4).abs() < 1e-9);
    // Stamps that do not parse: the model stands in.
    let blind = BaseTiming::learn(None, 0.3, 8.0, 7.9, Duration::ZERO);
    assert_eq!(blind.trial_s(0.3, 2.0, model_overhead_s, false), unlearned);
}

/// K3-2: the first trial of each kind replaces the estimate, in either direction; later
/// ones only lengthen it. And the first pair says so when the upfront ETA was off.
#[test]
fn the_first_trial_corrects_the_estimate() {
    let ms = Duration::from_millis;
    let mut fast = Expected::new(3.9);
    assert_eq!(fast.get(), ms(3900));
    fast.observe(ms(2400));
    assert_eq!(fast.get(), ms(2400), "corrected down");
    fast.observe(ms(2300));
    assert_eq!(fast.get(), ms(2400));
    fast.observe(ms(2600));
    assert_eq!(fast.get(), ms(2600));
    let mut slow = Expected::new(2.3);
    slow.observe(ms(4500));
    assert_eq!(slow.get(), ms(4500), "corrected up");
    // Within a quarter of the estimate: nothing to say.
    assert_eq!(corrected_eta(8.0, 9.5, 5, None), None);
    assert_eq!(corrected_eta(8.0, 3.0, 0, None), None);
    let line = corrected_eta(6.0, 10.0, 5, None).unwrap();
    assert!(
        line.contains("takes 10s, not the 6s estimated") && line.contains("up to 50s"),
        "{line}"
    );
    // The budget bounds what is left.
    let line = corrected_eta(6.0, 10.0, 5, Some(25.0)).unwrap();
    assert!(line.contains("up to 20s more for the 2 pairs"), "{line}");
}

/// K3-3: a cool-down is part of the budget. It is reserved with the trial after it, and
/// never waited past the end of the budget (9.2 slept the whole cool-down a pair's first
/// trial left, up to 5 s, and then ran the second trial: both past `--max-duration`).
#[tokio::test(start_paused = true)]
async fn a_cool_down_never_runs_past_the_budget() {
    let s = Duration::from_secs;
    let cancel = Cancel::new();
    let started = tokio::time::Instant::now();
    let mut pace = Pacing::new(Some(s(10)));
    assert!(pace.fits_trial(s(10)) && !pace.fits_trial(s(11)));
    // The first half of a pair took 6 s and ended throttled: 5 s to cool down.
    tokio::time::advance(s(6)).await;
    pace.after_trial(arm(TrialKind::Baseline), s(5));
    // The second half (2 s) fits by itself, not after the cool-down: it is not started …
    assert!(pace.fits(s(2)));
    assert!(!pace.fits_trial(s(2)));
    // … and the cool-down, which would end past the budget, is not waited.
    assert!(!pace.cool_off(&cancel).await.unwrap());
    assert_eq!(started.elapsed(), s(6), "nothing was waited");
    assert_eq!(pace.cooled, (0, Duration::ZERO));
    // A cool-down that fits is waited in full, once.
    pace.after_trial(arm(TrialKind::Candidate), s(3));
    assert!(pace.fits_trial(s(1)) && !pace.fits_trial(s(2)));
    assert!(pace.cool_off(&cancel).await.unwrap());
    assert_eq!(started.elapsed(), s(9));
    assert_eq!(pace.cooled, (1, s(3)));
    assert!(pace.cool_off(&cancel).await.unwrap());
    assert_eq!(started.elapsed(), s(9));
    assert_eq!(pace.left(), Some(s(1)));
    // What the arms last left is what a pair reserves for them.
    assert_eq!(pace.cool_after, [s(5), s(3)]);
    // Without a budget everything fits, and Ctrl-C still ends a cool-down.
    let mut free = Pacing::new(None);
    assert!(free.fits_trial(s(86_400)) && free.left().is_none());
    free.after_trial(0, s(5));
    cancel.cancel();
    assert!(free.cool_off(&cancel).await.is_err());
}

/// A secondary metric's noise floor reads the order each pair ran in, from the trials as
/// stored. 9.3.4 took every pair as run baseline first: an order effect (the second
/// trial of a pair running 20 % faster, whichever it was) read as noise.
#[test]
fn secondary_metrics_read_the_order_pairs_ran_in() {
    use TrialKind::{Baseline, Candidate};
    let mk = |kind, pair: u64, p99: f64| ProveTrial {
        kind,
        pair: Some(pair),
        ops_count: 600,
        censored_ops_count: 0,
        ..trial(300.0, p99, true)
    };
    // AB, BA, AB, BA: the second trial of each pair is 20 % faster.
    let trials = vec![
        mk(Baseline, 0, 100.0),
        mk(Candidate, 0, 80.0),
        mk(Candidate, 1, 100.0),
        mk(Baseline, 1, 80.0),
        mk(Baseline, 2, 100.0),
        mk(Candidate, 2, 80.0),
        mk(Candidate, 3, 100.0),
        mk(Baseline, 3, 80.0),
    ];
    let orders = pair_orders(&trials, 4);
    assert_eq!(orders, vec![false, true, false, true]);
    let p99 = |kind| {
        paired(&trials, kind, 4)
            .iter()
            .map(|t| t.p99_ms)
            .collect::<Vec<_>>()
    };
    let (a, b) = (p99(Baseline), p99(Candidate));
    let floor = noise_floor_of_pairs(&a, &b, &orders, 0.0);
    let one_order = noise_floor_of_pairs(&a, &b, &[false; 4], 0.0);
    assert!(
        floor < 0.05,
        "within one order the ratios do not move (the minimum): {floor}"
    );
    assert!(one_order > 0.2, "{one_order}");
}

/// K3-5: on a p99 proof whose p99 moved a lot between trials, a goodput steady at 300/s
/// printed "[−17 %, +20 %]": the objective's noise floor on another metric.
#[test]
fn secondary_metrics_use_their_own_spread() {
    use TrialKind::{Baseline, Candidate};
    let mk = |kind, pair: u64, goodput: f64, p99: f64| ProveTrial {
        kind,
        pair: Some(pair),
        ops_count: 600,
        censored_ops_count: 0,
        ..trial(goodput, p99, true)
    };
    let a = [
        mk(Baseline, 0, 300.0, 900.0),
        mk(Baseline, 1, 301.0, 1400.0),
        mk(Baseline, 2, 299.0, 800.0),
        mk(Baseline, 3, 300.0, 1500.0),
    ];
    let b = [
        mk(Candidate, 0, 300.0, 40.0),
        mk(Candidate, 1, 299.0, 60.0),
        mk(Candidate, 2, 301.0, 35.0),
        mk(Candidate, 3, 300.0, 55.0),
    ];
    let (a, b): (Vec<&ProveTrial>, Vec<&ProveTrial>) = (a.iter().collect(), b.iter().collect());
    // The objective's floor is many times the goodput's.
    let p99 = |ts: &[&ProveTrial]| ts.iter().map(|t| t.p99_ms).collect::<Vec<_>>();
    let orders = [false, true, true, false];
    assert!(noise_floor_of_pairs(&p99(&a), &p99(&b), &orders, 0.0) > 0.05);
    let sec = secondary(ProveObjective::P99, &a, &b, &orders, orders.len());
    let goodput = sec
        .iter()
        .find(|m| m.metric == "goodput_ops_per_s")
        .unwrap();
    // Its own spread, at the sequential boundary of four pairs (W2: ±6.6 %), far from the
    // objective's floor that printed [−17 %, +20 %].
    assert!(
        goodput.change.low > -0.08 && goodput.change.high < 0.08,
        "{goodput:?}"
    );
    assert!(goodput.change.low < 0.0 && goodput.change.high > 0.0);
    // And the other way round: a p99 keeps its own spread beside a steady goodput. Its
    // pairs' ratios are steady (every candidate ≈ 96 % faster) although each arm swings
    // by half: paired, the interval is narrow, and still wider than the goodput's (on the
    // log ratio: near −96 % the relative scale compresses every width).
    let sec = secondary(ProveObjective::Goodput, &a, &b, &orders, orders.len());
    let p99 = sec.iter().find(|m| m.metric == "p99_ms").unwrap();
    let width = |i: &Interval| i.high.ln_1p() - i.low.ln_1p();
    assert!(
        width(&p99.change) > width(&goodput.change),
        "{p99:?} {goodput:?}"
    );
    assert!(p99.change.high < 0.0, "{p99:?}");
}

/// K3-9: a p99 on a cliff. 1000 operations, 985 at 10 ms and 15 retried ones at 1 s: the
/// ranks 0.99·n ± 2·√(0.0099·n) (983..997) straddle the edge, so the p99 of a trial is
/// 10 ms or 1 s by chance. The trial says so, the note says so, and the pair's resolution
/// is the floor's.
#[test]
fn a_p99_on_a_cliff_is_said_and_widens_the_noise_floor() {
    use crate::trace::LatencyHistogram;
    let cliff = LatencyHistogram::from_counts([(10_000, 985), (1_000_000, 15)]);
    let spread = p99_spread_of(&cliff);
    assert!(p99_on_a_cliff(spread), "{spread}");
    // About a quarter of ln(100): the band spans 10 ms to 1 s.
    assert!((spread - 100f64.ln() / 4.0).abs() < 0.05, "{spread}");
    // The edge well below the band (5 % retried): the p99 is inside the slow mode.
    let inside = LatencyHistogram::from_counts([(10_000, 950), (1_000_000, 50)]);
    assert_eq!(p99_spread_of(&inside), 0.0);
    // A smooth tail: a few bins wide, no cliff.
    let smooth =
        LatencyHistogram::from_counts((0..1000).map(|i| ((10_000.0 * 1.01f64.powi(i)) as u64, 1)));
    let s = p99_spread_of(&smooth);
    assert!(s > 0.0 && !p99_on_a_cliff(s), "{s}");
    assert_eq!(p99_spread_of(&LatencyHistogram::default()), 0.0);

    let mk = |kind, pair: u64, p99: f64, spread: f64| ProveTrial {
        kind,
        pair: Some(pair),
        ops_count: 1000,
        censored_ops_count: 0,
        p99_spread_ratio: spread,
        ..trial(500.0, p99, true)
    };
    use TrialKind::{Baseline, Candidate};
    // The trials happen to agree: without the resolution the floor would be the minimum.
    let trials: Vec<ProveTrial> = (0..3)
        .flat_map(|i| [mk(Baseline, i, 10.0, spread), mk(Candidate, i, 10.0, 0.0)])
        .collect();
    let pairs = ab_pairs(ProveObjective::P99, &trials);
    assert_eq!(pairs[0].resolution, spread);
    let floor = convergence(ProveObjective::P99, &pairs, 6)[2].noise_floor_ratio;
    assert!((floor - spread).abs() < 1e-12, "{floor} vs {spread}");
    // Goodput is not a p99: its pairs carry no such resolution.
    assert_eq!(
        ab_pairs(ProveObjective::Goodput, &trials)[0].resolution,
        0.0
    );
    let judged: Vec<&ProveTrial> = trials.iter().collect();
    let note = cliff_note(&judged).unwrap();
    assert!(
        note.starts_with("p99 sits on a cliff: lengthen the trial (--trial)"),
        "{note}"
    );
    assert!(note.contains("In 3 of 6 trials"), "{note}");
    let calm: Vec<ProveTrial> = (0..3).map(|i| mk(Baseline, i, 10.0, s)).collect();
    assert_eq!(cliff_note(&calm.iter().collect::<Vec<_>>()), None);
    // The spread is stored only when there is one, and a 9.2 trial reads without it.
    let v = serde_json::to_value(&trials[1]).unwrap();
    assert!(v.get("p99_spread_ratio").is_none(), "{v}");
    let back: ProveTrial = serde_json::from_value(v).unwrap();
    assert_eq!(back.p99_spread_ratio, 0.0);
    assert!(serde_json::to_value(&trials[0]).unwrap()["p99_spread_ratio"].is_f64());
}

/// K5-3: every note of a result is redacted where it enters the result.
#[test]
fn notes_never_carry_url_credentials() {
    let mut out = output(4, ProveVerdict::Improved);
    out.notes.clear();
    out.add_note(
            "--save `op.toml` failed: cannot reach https://AKIAEXAMPLE:s3cr3t@minio.internal:9000/bucket; the proof is kept",
        );
    out.add_note("a budget stopped the prove (GET https://h/b/k?X-Amz-Signature=abcdef0123&X-Amz-Expires=60)");
    let all = out.notes.join("\n");
    assert!(
        !all.contains("s3cr3t") && !all.contains("abcdef0123"),
        "{all}"
    );
    assert!(all.contains("minio.internal:9000/bucket"), "{all}");
    assert_eq!(out.notes.len(), 2);
}

/// A proof in which nothing was compared offers no profile of a change it did not test
/// (9.2: `next: profile the changed operator` after a 0-pair, budget-stopped prove).
#[test]
fn a_proof_with_no_pair_offers_no_profile_of_the_change() {
    let mut none = output(0, ProveVerdict::Inconclusive);
    assert!(none.next().is_empty());
    // A sizing trial ran before the budget ended: its runs can still be listed.
    none.trials.push(trial(50.0, 10.0, true));
    let next = none.next();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].cli, "oprobe show --list --all");
    let done = output(4, ProveVerdict::Improved).next();
    // The profile of the change, the proof again saving it (11.1 U3), its trials.
    assert_eq!(done.len(), 3);
    assert!(done[0].cli.starts_with("oprobe run "), "{}", done[0].cli);
    assert!(done[1].cli.ends_with("--save op.toml"), "{}", done[1].cli);
}

/// W1 (11.0): after an inconclusive proof, the run's next provable finding (10.1 offered
/// only the trials).
#[test]
fn an_inconclusive_proof_offers_the_next_finding() {
    let mut out = output(12, ProveVerdict::Inconclusive);
    out.others = vec![("errors".into(), "oprobe prove r errors".into())];
    let next = out.next();
    assert_eq!(next[0].cli, "oprobe prove r errors");
    assert_eq!(next[1].cli, "oprobe show --list --all");
}

/// A run whose secret was given by value (`--set options.secret_access_key=…`) cannot be
/// replayed with it: oprobe stored no secret. When the prove then fails for want of
/// credentials, the error says so (9.2: the plain `auth.no_credentials` of a first run).
#[test]
fn a_prove_without_the_runs_secret_says_it_was_not_stored() {
    let no_creds = || -> anyhow::Error {
        OprobeError::new(
            ErrorCode::AuthNoCredentials,
            "no credentials found for s3://b",
        )
        .with_hint("set AWS_ACCESS_KEY_ID")
        .into()
    };
    let lost = vec!["options.secret_access_key".to_owned()];
    let e = explain_unstored_secrets(no_creds(), "s3", &lost);
    let b = crate::errors::classify(&e, "s3");
    assert_eq!(b.code, ErrorCode::AuthNoCredentials);
    assert!(
        b.message.contains("no credentials found")
            && b.message.contains("options.secret_access_key by value")
            && b.message.contains("stores no secret"),
        "{}",
        b.message
    );
    assert!(b.hint.unwrap().starts_with("provide the credentials"));
    // Nothing was given by value, or the failure is something else: the error as it is.
    let e = explain_unstored_secrets(no_creds(), "s3", &[]);
    assert_eq!(
        crate::errors::classify(&e, "s3").hint.as_deref(),
        Some("set AWS_ACCESS_KEY_ID")
    );
    let other: anyhow::Error =
        OprobeError::new(ErrorCode::UsageInvalidArgument, "bad value").into();
    let e = explain_unstored_secrets(other, "s3", &lost);
    assert_eq!(crate::errors::classify(&e, "s3").message, "bad value");
}

/// CI on 9.2.0, `lab://ratelimit` (300 requests/s, burst 20; fitted 270/s): the sizing
/// trial of `layers.concurrent_limit.http=2` ran 311/s with no throttle in its two
/// seconds and was chosen; in the A/B pairs it throttled 2.7 % and the verdict was
/// `worse`. A value whose own trial sends more than the fitted limit is not feasible.
#[tokio::test]
async fn sizing_a_rate_limit_stays_under_the_fitted_rate() {
    // (requests/s, throttled share, p99 ms) at each cap, as CI measured them.
    fn at(v: u64) -> (f64, f64, f64) {
        match v {
            1 => (155.0, 0.0, 8.0),
            2 => (311.0, 0.0, 7.0),
            3 => (300.0, 0.027, 1500.0),
            _ => (300.0, 0.05, 1700.0),
        }
    }
    struct Lab(Feasible, Vec<u64>);
    impl Measure for Lab {
        async fn measure(&mut self, v: u64) -> Result<Option<ProveTrial>> {
            self.1.push(v);
            let (rps, throttled, p99) = at(v);
            let feasible = self
                .0
                .admits(1000, 1000, (throttled * 1000.0).round() as u64, 0.0, rps);
            Ok(Some(ProveTrial {
                throttled_request_ratio: throttled,
                ..trial(rps, p99, feasible)
            }))
        }
    }
    let d = Domain::Count { min: 1, max: 4 };
    let limits = Feasible {
        max_throttle: 0.001,
        max_error: 0.01,
        max_requests_per_s: Some(270.0),
        max_requests_per_op: None,
    };
    for obj in [ProveObjective::P99, ProveObjective::Goodput] {
        let mut lab = Lab(limits, Vec::new());
        assert_eq!(search(d, 1, obj, 8, &mut lab).await.unwrap(), (1, true));
        assert_eq!(lab.1, [1, 2], "2 is over the fitted rate: the climb ends");
    }
    // 9.2's rule (the throttle of the trial alone) chose 2.
    let mut lab = Lab(
        Feasible {
            max_requests_per_s: None,
            ..limits
        },
        Vec::new(),
    );
    let got = search(d, 1, ProveObjective::P99, 8, &mut lab).await;
    assert_eq!(got.unwrap(), (2, true));
    // No value under the rate: none is feasible, and the result says so.
    let mut lab = Lab(
        Feasible {
            max_requests_per_s: Some(100.0),
            ..limits
        },
        Vec::new(),
    );
    let (_, feasible) = search(d, 1, ProveObjective::P99, 8, &mut lab)
        .await
        .unwrap();
    assert!(!feasible);
    // Exactly at the limit is within it; a trial that counted nothing never is.
    assert!(limits.admits(10, 10, 0, 0.0, 270.0));
    assert!(!limits.admits(0, 0, 0, 0.0, 1.0));
}

/// A throttled share over `--max-throttle` by chance alone is feasible: a cap at an
/// in-flight limit of 8 that saw 3 throttled answers in 1 300 requests (0.23 %, against
/// 0.1 %) was refused, sized at 7, and cost 11 % goodput. Beyond chance (z > 2) it is
/// not.
#[test]
fn a_throttled_share_over_the_limit_by_chance_is_feasible() {
    let limits = Feasible {
        max_throttle: 0.001,
        max_error: 0.01,
        max_requests_per_s: None,
        max_requests_per_op: None,
    };
    assert!(limits.admits(1240, 1300, 3, 0.0, 1300.0));
    assert!(
        !limits.admits(1240, 1300, 9, 0.0, 1300.0),
        "0.7 % is the cap's doing"
    );
    assert!(!limits.admits(1240, 1300, 60, 0.0, 1300.0));
    assert!(limits.admits(1240, 1300, 0, 0.0, 1300.0));
}

/// v10 P1.3: a fitted limit is tested with one step above it (2 trials, not 5–6). The
/// step is kept only when it is feasible and better; a fitted value that is not feasible
/// (the fit was too high) falls back to the bracket search.
#[tokio::test]
async fn fitted_sizing_tests_the_fit_and_one_step_above() {
    // An in-flight limit of 8: over it the service throttles; under it the cap queues.
    struct Lab(Vec<u64>);
    impl Measure for Lab {
        async fn measure(&mut self, v: u64) -> Result<Option<ProveTrial>> {
            self.0.push(v);
            let feasible = v <= 8;
            let p99 = if feasible { 800.0 / v as f64 } else { 1500.0 };
            Ok(Some(trial(100.0, p99, feasible)))
        }
    }
    let d = Domain::Count { min: 1, max: 32 };
    let mut lab = Lab(Vec::new());
    let got = search_fitted(d, 8, ProveObjective::P99, 8, &mut lab).await;
    assert_eq!(got.unwrap(), (8, true));
    assert_eq!(lab.0, [8, 10], "the fit and a quarter more");
    // A fit a little low: the step up is feasible and better, and taken.
    let mut lab = Lab(Vec::new());
    let got = search_fitted(d, 6, ProveObjective::P99, 8, &mut lab).await;
    assert_eq!(got.unwrap(), (7, true));
    assert_eq!(lab.0, [6, 7]);
    // A fit too high: the bracket search finds the limit below it.
    let mut lab = Lab(Vec::new());
    let (v, feasible) = search_fitted(d, 12, ProveObjective::P99, 8, &mut lab)
        .await
        .unwrap();
    assert!(feasible && (6..=8).contains(&v), "{v} {:?}", lab.0);
    assert_eq!(lab.0[0], 12, "the fitted value is not measured twice");
    assert_eq!(lab.0.iter().filter(|x| **x == 12).count(), 1);
}

/// 11.0 writes `oprobe.prove/11` and reads 10.x prove results too: they read as this
/// version's (`/9` and older do not).
#[test]
fn a_10_x_prove_result_reads_as_this_versions() {
    assert_eq!(PROVE_SCHEMA, "oprobe.prove/11");
    let out = output(12, ProveVerdict::Improved);
    let mut v = serde_json::to_value(&out).unwrap();
    v["schema"] = "oprobe.prove/10".into();
    let back = ProveOutput::from_json_slice(&serde_json::to_vec(&v).unwrap()).unwrap();
    assert_eq!(back.schema, PROVE_SCHEMA);
    assert_eq!(back.verdict, out.verdict);
    v["schema"] = "oprobe.prove/9".into();
    let e = ProveOutput::from_json_slice(&serde_json::to_vec(&v).unwrap()).unwrap_err();
    assert!(e.contains("oprobe.prove/9"), "{e}");
}

/// C11 (11.1): the `rate_limit` start is the fitted rate × the time a request holds the
/// service, over the measured window: a cold warm-up (handshakes, a cold cache) and the wait
/// for a connection are not part of it.
#[test]
fn the_rate_limit_start_reads_the_measured_window() {
    let mut run = crate::analysis::simulate::tests::straggler_run();
    run.reqs.clear();
    for i in 0..100i64 {
        let mut q = crate::analysis::outliers::test_req(i * 1000, 20_000);
        q.queue_us = 5_000;
        q.total_us = 25_000;
        run.reqs.push(q);
    }
    for i in 0..100i64 {
        run.reqs
            .push(crate::analysis::outliers::test_req(-1_000_000 + i, 900_000));
    }
    let s = plan::mean_request_s(&run);
    assert!((s - 0.020).abs() < 1e-9, "{s}");
}

/// E1 (11.1 review): the prove's shared dataset is deleted with the profile its trials ran
/// with — secrets restored — never the stored spec, whose secrets are `<redacted>` (11.1 got
/// a 403 there and left the dataset billed).
#[tokio::test(flavor = "multi_thread")]
async fn the_shared_dataset_is_deleted_with_the_trials_credentials() {
    let d = tempfile::tempdir().unwrap();
    let ctx = Ctx::new(
        crate::app::EventSink::silent(),
        crate::store::Paths {
            config_file: d.path().join("config.toml"),
            data_dir: d.path().join("data"),
        },
    );
    let lab = crate::lab::LabServer::spawn("127.0.0.1:0", Default::default())
        .await
        .unwrap();
    let (gate, refused) = signed_by("AKIDTRIALS", &lab.endpoint_url).await;
    let mut p = lab.profile("bkt");
    for (k, v) in [("endpoint", gate.as_str()), ("access_key_id", "AKIDTRIALS")] {
        p.operator.options.insert(k.to_owned(), v.to_owned());
    }
    let shared = SharedDataset::new(RunId::new().to_string());
    let root = shared.root_for(&ctx, &p, false).expect("shared");
    let target = p.operator.target().unwrap();
    let op = crate::engine::operator::base_operator(&target).unwrap();
    let op = crate::engine::operator::admin_operator(&op, &target).unwrap();
    for i in 0..3 {
        op.write(&format!("{root}{i}"), "x").await.unwrap();
    }
    assert_eq!(lab.stored_object_count(), 3);
    let pending = crate::store::pending::dir(&d.path().join("data"));
    assert_eq!(std::fs::read_dir(&pending).unwrap().count(), 1);
    shared.delete(&ctx).await;
    assert_eq!(refused.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert_eq!(lab.stored_object_count(), 0, "{:?}", lab.stored_keys());
    assert_eq!(std::fs::read_dir(&pending).unwrap().count(), 0);
    // The gate does refuse what a stored spec would sign with.
    let mut stored = p.clone();
    stored.operator = stored.operator.redacted();
    let r = crate::engine::cleanup::delete_prefix_of(&stored, &shared.prefix()).await;
    assert!(!r.is_ok_and(|c| c.verified));
    assert!(refused.load(std::sync::atomic::Ordering::Relaxed) > 0);
}

/// A service that checks who signs, in front of `lab` (which checks nothing): a connection
/// whose first request is not signed with `key` gets a 403, any other reaches the lab.
/// Returns its endpoint and the count of refusals.
async fn signed_by(key: &str, lab: &str) -> (String, std::sync::Arc<std::sync::atomic::AtomicU64>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let refused = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (signed, count) = (format!("Credential={key}/"), refused.clone());
    let lab = lab.trim_start_matches("http://").to_owned();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let (signed, lab, count) = (signed.clone(), lab.clone(), count.clone());
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    if client.read_buf(&mut head).await.unwrap_or(0) == 0 {
                        return;
                    }
                }
                if !String::from_utf8_lossy(&head).contains(&signed) {
                    count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let _ = client
                        .write_all(
                            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    return;
                }
                let mut server = tokio::net::TcpStream::connect(&lab).await.unwrap();
                server.write_all(&head).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
            });
        }
    });
    (endpoint, refused)
}

/// 17.0: a deadline that follows p95 is a straggler's own time once about one request in twenty
/// is one: the percentile leaves room for three times as many as were seen.
#[test]
fn the_tail_cut_follows_a_percentile_clear_of_the_stragglers() {
    assert_eq!(tail_cut_percentile(0.005), 95);
    assert_eq!(tail_cut_percentile(0.016), 95);
    assert_eq!(tail_cut_percentile(0.03), 90);
    assert_eq!(tail_cut_percentile(0.05), 85);
    assert_eq!(tail_cut_percentile(0.4), 50);
    assert_eq!(tail_cut_percentile(f64::MIN_POSITIVE), 95);
}

/// 17.0: `read.gap` is sized among the values that merge requests. A slow first trial made
/// smaller gaps look as good, and the search went down to one that merged nothing.
#[tokio::test]
async fn a_gap_that_merges_nothing_is_never_chosen() {
    const MIB: u64 = 1 << 20;
    // The ranges lie `apart`; the first trial meets a slow moment.
    struct Lab(u64, Vec<u64>);
    impl Measure for Lab {
        async fn measure(&mut self, v: u64) -> Result<Option<ProveTrial>> {
            self.1.push(v);
            let merged = v >= self.0;
            let requests = if merged { 200 } else { 1640 };
            let goodput = if merged && self.1.len() > 1 {
                110.0
            } else {
                100.0
            };
            Ok(Some(ProveTrial {
                requests_count: requests,
                ..trial(goodput, 10.0, LIMITS.admits(100, requests, 0, 0.0, 1.0))
            }))
        }
    }
    const LIMITS: Feasible = Feasible {
        max_throttle: 0.001,
        max_error: 0.01,
        max_requests_per_s: None,
        max_requests_per_op: Some(16.4 * 0.97),
    };
    let d = Domain::Bytes {
        min: 4 << 10,
        max: 32 * MIB,
    };
    for (apart, at_most) in [(2 * MIB, 4 * MIB), (6 * MIB, 16 * MIB)] {
        let mut lab = Lab(apart, Vec::new());
        let got = search_merging(d, 2 * MIB, ProveObjective::Goodput, 8, LIMITS, &mut lab);
        let (v, feasible) = got.await.unwrap();
        assert!(feasible, "{:?}", lab.1);
        assert!((apart..=at_most).contains(&v), "{v}: {:?}", lab.1);
    }
}

/// The trials of six pairs: `(error_ratio, p50 ms)` of each side.
fn sides(a: (f64, f64), b: (f64, f64)) -> Vec<ProveTrial> {
    (0..6)
        .flat_map(|pair| {
            [
                (TrialKind::Baseline, a, 400.0),
                (TrialKind::Candidate, b, 60.0),
            ]
            .map(|(kind, (error_ratio, p50), p99)| {
                let wobble = 1.0 + 0.01 * (pair % 3) as f64;
                ProveTrial {
                    error_ratio,
                    p50_ms: Some(p50 * wobble),
                    ops_count: 2000,
                    ..pair_trial(kind, pair, 100.0, p99 * wobble, false)
                }
            })
        })
        .collect()
}

/// 18.3 A: a gain that fails more operations beyond chance is a trade-off that says so,
/// under the error ratio a run allows too; what chance explains is no cost.
#[test]
fn a_gain_that_fails_more_operations_is_a_trade_off() {
    let decided = |trials: &[ProveTrial]| {
        let mut test = AbTest::new(false, 6, 6);
        for p in ab_pairs(ProveObjective::P99, trials) {
            test.push(p);
        }
        let mut notes = Vec::new();
        let d = decide(
            AbRun {
                test,
                decision: AbDecision::Decided,
                unjudged: None,
                ran_on: false,
            },
            trials,
            (6, 6, 6),
            ProveObjective::P99,
            &crate::report::fixture::run(),
            Duration::from_secs(2),
            (0.01, 0.01),
            &mut notes,
        );
        (d.verdict, notes)
    };
    let (verdict, notes) = decided(&sides((0.0, 10.0), (0.004, 10.0)));
    assert_eq!(verdict, ProveVerdict::TradeOff, "{notes:?}");
    assert!(
        notes
            .iter()
            .any(|n| n.contains("0.40 % of its operations fail (0.00 % did)")),
        "{notes:?}"
    );
    // Six more of 12 000 is chance; so is as many on both sides.
    assert_eq!(
        decided(&sides((0.0, 10.0), (0.0005, 10.0))).0,
        ProveVerdict::Improved
    );
    assert_eq!(
        decided(&sides((0.004, 10.0), (0.004, 10.0))).0,
        ProveVerdict::Improved
    );
    // Over what the run allows, it stays inconclusive.
    assert_eq!(
        decided(&sides((0.0, 10.0), (0.05, 10.0))).0,
        ProveVerdict::Inconclusive
    );

    let mut o = output(6, ProveVerdict::TradeOff);
    o.trials = sides((0.0, 10.0), (0.004, 10.0));
    let lead = o.lead_sentence();
    assert!(
        lead.contains("but 0.40 % of its operations fail (0.00 % did)"),
        "{lead}"
    );
}

/// 18.3 A: undecided or worse, it is said too.
#[test]
fn more_failures_are_said_whatever_was_decided() {
    for verdict in [ProveVerdict::Inconclusive, ProveVerdict::Worse] {
        let mut o = output(6, verdict);
        o.trials = sides((0.0, 10.0), (0.004, 10.0));
        let lead = o.lead_sentence();
        assert!(
            lead.contains("0.40 % of its operations fail (0.00 % did)"),
            "{lead}"
        );
    }
}

/// 18.3 B: the p50 that pays for a better mean or p99 is in the lead sentence.
#[test]
fn a_p50_that_got_worse_is_in_the_lead_sentence() {
    let mut o = output(6, ProveVerdict::Improved);
    o.trials = sides((0.0, 31.0), (0.0, 61.6));
    let lead = o.lead_sentence();
    assert!(
        lead.contains("but the p50 got worse (31.3ms → 62.2ms)"),
        "{lead}"
    );
    // Of units of work, theirs.
    for t in &mut o.trials {
        t.units_count = Some(100);
        t.unit_p50_ms = Some(20.0);
    }
    assert!(!o.lead_sentence().contains("p50"));
    // Within the noise, nothing.
    o.trials = sides((0.0, 31.0), (0.0, 31.5));
    assert!(!o.lead_sentence().contains("p50"));
}

/// 18.3 O: a run whose only finding is no operator change is told what to do about that one.
#[test]
fn nothing_to_prove_says_what_the_finding_needs() {
    let mut run = crate::report::fixture::run();
    run.report.findings = vec![crate::model::Finding {
        code: "client_bound".into(),
        remedy: crate::analysis::findings::remedy("client_bound", None),
        ..Default::default()
    }];
    let e = choose_change(&run, &ProveRequest::default()).unwrap_err();
    let e = crate::errors::classify(&e, "s3");
    let hint = e.hint.unwrap_or_default();
    assert!(hint.starts_with("see to `client_bound` first"), "{hint}");
    assert!(!hint.contains("concurrent_limit"), "{hint}");
}

/// A proof of +30 % goodput in six pairs.
pub(crate) fn proof() -> ProveOutput {
    let mut o = output(6, ProveVerdict::Improved);
    o.trials = sides((0.0, 10.0), (0.0, 10.0));
    for t in &mut o.trials {
        t.goodput_ops_per_s = if t.kind == TrialKind::Candidate {
            130.0
        } else {
            100.0
        };
    }
    o
}

/// The count of failures beyond chance is exact: ten against none of as many operations is,
/// nine is not, and a side eight times as large does not turn two into a rise.
#[test]
fn a_rise_in_failures_is_counted_exactly() {
    use super::ab::failures_rose as rose;
    assert!(rose((0.0, 5000.0), (10.0, 5000.0)).is_some());
    assert!(rose((0.0, 5000.0), (9.0, 5000.0)).is_none());
    assert!(rose((0.0, 28_000.0), (2.0, 4000.0)).is_none());
    assert!(rose((0.0, 28_000.0), (5.0, 4000.0)).is_some());
    assert!(rose((100.0, 5000.0), (120.0, 5000.0)).is_none());
    assert!(rose((1000.0, 50_000.0), (1200.0, 50_000.0)).is_some());
    assert!(rose((10.0, 5000.0), (0.0, 5000.0)).is_none());
    assert!(rose((0.0, 0.0), (10.0, 5000.0)).is_none());
}
