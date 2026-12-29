//! Lab convergence (design v6 §8 "Tests"): `prove` on each lab fault. For every scenario the
//! run names the right finding with the right remedy path (and no sizing number), `prove`
//! sizes the remedy to a value within tolerance of the lab's true limit, and the verdict on the
//! objective is `improved` (`trade_off` for the cap under a rate limit, which costs goodput by
//! construction). A fault-free lab invents no limit.
//!
//! Objectives follow what the remedy changes on OpenDAL's defaults (retry after 1 s, no
//! jitter): capping requests in flight removes the throttled operations' 1 s backoffs from
//! the tail but cannot raise goodput when spare workers already keep the service at its limit,
//! so the throttle-family cases prove on p99; stragglers and serial reads prove on goodput.
//!
//! No run is repeated until it passes (9.2 retried up to 3 times, which hid scenarios that
//! decided one time in three). Every scenario decides by construction: its workload sits
//! well inside or well outside the lab's limit, by arithmetic that holds on a machine twice as
//! fast or twice as slow (the comments say which), and no test bounds wall-clock time.

use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;

/// One lab test at a time, also under `cargo test`, which runs a binary's tests as threads of
/// one process (nextest runs each in its own process; `.config/nextest.toml` groups them).
/// Every test measures — a prove's noise floor, a top finding, a fitted limit — and two at
/// once load the same cores and measure each other.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Env {
    dir: tempfile::TempDir,
    _one: std::sync::MutexGuard<'static, ()>,
}

impl Env {
    fn new() -> Self {
        Self {
            // A test that failed while holding it poisons nothing the next one needs.
            _one: ONE_AT_A_TIME
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// `oprobe ARGS -o json`.
    fn json(&self, args: &[&str]) -> Value {
        let o: Output = Command::new(env!("CARGO_BIN_EXE_oprobe"))
            .env("OPROBE_DATA_DIR", self.path("data"))
            .env("OPROBE_CONFIG", self.path("config.toml"))
            .env_remove("OPROBE_OUTPUT")
            .args(["--color", "never", "-q"])
            .args(args)
            .args(["-o", "json"])
            // A run's full report (the brief is the default).
            .args(matches!(args.first(), Some(&("run" | "demo"))).then_some("--detail"))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(
            o.status.code().is_some_and(|c| c == 0 || c == 3),
            "oprobe {args:?} failed: {stderr}\n{}",
            String::from_utf8_lossy(&o.stdout)
        );
        serde_json::from_slice(&o.stdout)
            .unwrap_or_else(|e| panic!("oprobe {args:?}: stdout is not JSON ({e}); {stderr}"))
    }

    /// `oprobe run ARGS`: the run's report, which has finding `code`. Once, unless the report
    /// itself says that the client stood still: that measured the machine, not the lab, and is
    /// measured again, as `prove` does with such a trial. (A macOS runner that stopped for
    /// 0.12 s of 3 s set the bandwidth lab's streams in step, and a cap that streams share shows
    /// only when their number varies.)
    fn run_finding(&self, args: &[&str], code: &str) -> Value {
        let mut a = vec!["run"];
        a.extend_from_slice(args);
        let run = || self.json(&a)["runs"][0]["report"].clone();
        let mut r = run();
        for _ in 0..2 {
            // A client that stood still or was busy withholds timing findings by design: that
            // says nothing about the fault, so it is measured again.
            let disturbed = r["self"]["client_stalled_ms"].as_f64().unwrap_or(0.0) > 0.0
                || r["self"]["client_saturated"] == true;
            if !disturbed || finding(&r, code).is_some() {
                break;
            }
            r = run();
        }
        // What decides a finding, when it is missing: the operations and their stages, the
        // bodies (rates per stream decide a bandwidth cap), the client's own load (9.11 R1: a
        // macOS run found no limit at all, and the message did not say why).
        assert!(
            finding(&r, code).is_some(),
            "{args:?}: no `{code}` finding: {:#}\n{:#}\nsummary {}\nstages {}\nbytes {}\nself {}\nwarnings {}",
            r["findings"],
            r["capacity"]["hypotheses"],
            r["summary"],
            r["stages"],
            r["bytes"],
            r["self"],
            r["warnings"]
        );
        r
    }

    /// The finding's `next` command exactly as printed (the output flags aside): it must be an
    /// `oprobe prove`.
    fn run_next(&self, f: &Value) -> Value {
        let next = f["remedy"]["next"].as_str().unwrap();
        let args: Vec<&str> = next.split_whitespace().collect();
        assert_eq!(&args[..2], ["oprobe", "prove"], "{next}");
        self.json(&args[1..])
    }

    /// `oprobe prove RUN CODE ARGS` (short trials).
    fn prove(&self, run_id: &str, code: &str, extra: &[&str]) -> Value {
        let mut a = vec!["prove", run_id, code];
        if !extra.contains(&"--trial") {
            a.extend_from_slice(&["--trial", "1s"]);
        }
        a.extend_from_slice(extra);
        self.json(&a)
    }
}

fn finding<'a>(report: &'a Value, code: &str) -> Option<&'a Value> {
    report["findings"]
        .as_array()?
        .iter()
        .find(|f| f["code"] == code)
}

/// The finding names its remedy path and carries no sizing number (T1, T2); its `next` proves
/// the remedy on the objective it is proved on (W8: p99 for the throttle family).
fn check_finding(report: &Value, code: &str, path: Option<&str>) -> Value {
    let f = finding(report, code).unwrap().clone();
    assert_eq!(f["remedy"]["path"].as_str(), path, "{code}: {f:#}");
    let text = f["remedy"]["text"].as_str().unwrap().replace("HTTP/2", "");
    assert!(
        !text.chars().any(|c| c.is_ascii_digit()),
        "no number in the remedy: {text}"
    );
    let id = report["run"]["id"].as_str().unwrap();
    let objective = match code {
        "throttling" | "rate_limit" => " --objective p99",
        _ => "",
    };
    assert_eq!(
        f["remedy"]["next"].as_str().unwrap(),
        format!("oprobe prove {id} {code}{objective}")
    );
    f
}

fn sized(p: &Value) -> String {
    p["sizing"]["value"]
        .as_str()
        .unwrap_or_else(|| panic!("a sized value: {p:#}"))
        .to_owned()
}

fn improved(p: &Value) {
    assert_eq!(p["verdict"], "improved", "{p:#}");
    in_range(p);
}

/// A cap under a token bucket trades goodput for the p99 by construction (one request in
/// flight sends at most 82 requests/s of the 100 the lab allows): the verdict says so
/// (design v10 P1.5; 9.12 called it `improved`).
fn trade_off_on_goodput(p: &Value) {
    assert_eq!(p["verdict"], "trade_off", "{p:#}");
    let notes = p["notes"].to_string();
    assert!(notes.contains("at the cost of goodput"), "{notes}");
    in_range(p);
}

fn in_range(p: &Value) {
    let d = &p["objective_delta"];
    let (lo, hi) = (d["low"].as_f64().unwrap(), d["high"].as_f64().unwrap());
    assert!(lo > -1.0 && lo <= hi, "the interval stays in range: {d}");
    // Trials are children of the prove.
    assert!(p["trials"].as_array().unwrap().len() >= 4);
}

/// An in-flight limit of 8: the cap is sized at the limit and removes the 1 s backoffs from
/// the tail.
///
/// 32 workers against 8 slots: 24 are rejected as soon as they start, however they line up
/// (a worker that finds no slot is rejected, and sleeps 1 s), so every run throttles. A 1 s
/// trial holds at most 8 × 1 s / 5 ms = 1 600 operations, of which those 24 are 1.5 % or
/// more: the baseline's p99 is the backoff on any machine.
#[test]
fn an_inflight_limit_is_capped_at_the_limit() {
    let env = Env::new();
    let r = env.run_finding(&["lab://throttle", "-c", "32", "-d", "2s"], "throttling");
    let f = check_finding(&r, "throttling", Some("layers.concurrent_limit.http"));
    assert_eq!(f["remedy"]["with"][0], "layers.retry.jitter");
    let p = env.prove(
        r["run"]["id"].as_str().unwrap(),
        "throttling",
        &["--objective", "p99"],
    );
    let n: u64 = sized(&p).parse().unwrap();
    assert!((6..=9).contains(&n), "sized {n}, the lab throttles above 8");
    improved(&p);
    let rust = p["diff"]["rust"].as_str().unwrap();
    assert!(
        rust.contains(&format!("with_http_concurrent_limit({n})")),
        "{rust}"
    );
    assert!(
        p["diff"]["toml"]
            .as_str()
            .unwrap()
            .contains("concurrent_limit")
    );
}

/// A token bucket of 100 requests/s: a rate limit, sized from rate × latency so the capped
/// client stays under the rate. The client retries quickly with jitter: with OpenDAL's default
/// (1 s, no jitter) the workers wake in step and a 2 s run of a token bucket cannot be told
/// from an in-flight limit — the remedy path is the same either way.
///
/// The lab's numbers decide the cap on every machine (`lab::RATELIMIT_LATENCY_MS`): one
/// request in flight sends at most 82 requests/s, two at least 133.
#[test]
fn a_rate_limit_is_capped_under_the_rate() {
    let env = Env::new();
    let limit = oprobe::lab::RATELIMIT_REQUESTS_PER_S;
    let r = env.run_finding(
        &[
            "lab://ratelimit",
            "-d",
            "2s",
            "--set",
            "layers.retry.min_delay=50ms",
            "--set",
            "layers.retry.jitter=on",
        ],
        "rate_limit",
    );
    check_finding(&r, "rate_limit", Some("layers.concurrent_limit.http"));
    let rps = finding(&r, "rate_limit").unwrap()["evidence"]["values"]["fitted_requests_per_s"]
        .as_f64()
        .unwrap();
    assert!(
        (limit * 0.8..=limit * 1.2).contains(&rps),
        "fitted {rps}/s, the lab allows {limit}"
    );
    assert!(
        r["capacity"]["inflight_ceiling"].is_null(),
        "not an in-flight limit (A1)"
    );
    let p = env.prove(
        r["run"]["id"].as_str().unwrap(),
        "rate_limit",
        &["--objective", "p99"],
    );
    let n: u64 = sized(&p).parse().unwrap();
    assert_eq!(
        n, 1,
        "one request in flight fits under the rate, two do not"
    );
    trade_off_on_goodput(&p);
    // The capped client runs under the lab's rate.
    for t in p["trials"].as_array().unwrap() {
        if t["kind"] == "candidate" {
            let gp = t["goodput_ops_per_s"].as_f64().unwrap();
            assert!(gp <= limit, "{gp} ops/s over a {limit}/s limit");
        }
    }
}

/// The default `lab://ratelimit` (OpenDAL's default retry: 1 s backoff, no jitter) is a rate
/// limit, not an in-flight limit: the workers wake in step and throttle only above a couple of
/// requests in flight, but the bursts the bucket serves after each lull are more than any cap
/// of that size carries (design 6.3 A1).
///
/// 16 workers ask for 16 / 12 ms = 1 300 requests/s of a bucket that refills 100: every run
/// throttles, on any machine. Between the wakes one worker runs alone (it sends 82
/// requests/s at most, under the rate), so the bucket refills, and each wake is served a
/// burst of up to 30 within a few milliseconds.
#[test]
fn the_default_rate_limit_lab_is_a_rate_limit() {
    let env = Env::new();
    let r = env.run_finding(&["lab://ratelimit"], "rate_limit");
    assert!(
        finding(&r, "throttling").is_none(),
        "the rate limit read as an in-flight limit: {:#}",
        r["capacity"]["hypotheses"]
    );
    let f = check_finding(&r, "rate_limit", Some("layers.concurrent_limit.http"));
    assert!(
        r["capacity"]["inflight_ceiling"].is_null(),
        "not an in-flight limit (A1)"
    );
    // The timeline shows the request rate and the throttled responses where they happened.
    let tl = r["timeline"].as_array().unwrap();
    let requests: u64 = tl
        .iter()
        .map(|p| p["requests_count"].as_u64().unwrap())
        .sum();
    let throttled: u64 = tl
        .iter()
        .map(|p| p["throttled_count"].as_u64().unwrap())
        .sum();
    assert_eq!(
        requests,
        r["connections"]["requests_count"].as_u64().unwrap()
    );
    assert_eq!(
        throttled,
        r["resilience"]["throttled_responses_count"]
            .as_u64()
            .unwrap()
    );
    // W8: the finding's `next`, exactly as printed (default trials, its objective), decides.
    let p = env.run_next(&f);
    assert_eq!(p["objective"], "p99", "{p:#}");
    trade_off_on_goodput(&p);
}

/// The default `lab://throttle` (64 workers over an in-flight limit of 8): the finding's
/// `next`, run exactly as printed, proves the cap `improved` on p99 (W8: 9.0's `next` named no
/// objective, and at 16 workers the throttled operations' backoffs sat above the p99). The
/// 56 workers the lab rejects are 1.75 % of the most a 2 s trial can hold
/// (`lab::THROTTLE_CONCURRENCY`).
#[test]
fn the_default_throttle_lab_proves_its_next_command() {
    let env = Env::new();
    let r = env.run_finding(&["lab://throttle"], "throttling");
    let f = check_finding(&r, "throttling", Some("layers.concurrent_limit.http"));
    let p = env.run_next(&f);
    assert_eq!(p["finding"], "throttling");
    assert_eq!(p["objective"], "p99", "{p:#}");
    let n: u64 = sized(&p).parse().unwrap();
    assert!((6..=9).contains(&n), "sized {n}, the lab throttles above 8");
    improved(&p);
    // The A/B order of the pairs is drawn from the run's seed, and the result says so (W11).
    let notes = p["notes"].as_array().unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n.as_str().unwrap().contains("A/B order")),
        "{notes:?}"
    );
}

/// Zipf reads over per-key buckets of 40 requests/s: a key limit. Its remedy is the key
/// layout, not a layer: `next` shows the hot keys, and `prove` refuses it (W9: 9.0 said "not a
/// layer" and suggested `prove … key_limit`).
#[test]
fn a_hot_key_is_a_key_limit() {
    let env = Env::new();
    // 4 s: 2 s hold about 100 requests, and a rate read from so few was 17/s once in 146 runs
    // (34 to 47 in 40 runs of 4 s).
    let r = env.run_finding(&["lab://hotkey", "-d", "4s"], "key_limit");
    let f = finding(&r, "key_limit").unwrap();
    assert!(f["remedy"]["path"].is_null(), "{f:#}");
    let text = f["remedy"]["text"].as_str().unwrap();
    assert!(text.contains("no layer lifts the cap"), "{text}");
    let id = r["run"]["id"].as_str().unwrap();
    assert_eq!(
        f["remedy"]["next"].as_str().unwrap(),
        format!("oprobe show {id} --detail")
    );
    let rps = f["evidence"]["values"]["fitted_requests_per_s"]
        .as_f64()
        .unwrap();
    assert!(
        (20.0..=60.0).contains(&rps),
        "fitted {rps}/s per key, the lab allows 40"
    );
    let e = refused(&env, id, "key_limit");
    let msg = e["message"].as_str().unwrap();
    assert!(msg.contains("no operator remedy to prove"), "{e:#}");
    let hint = e["hint"].as_str().unwrap();
    assert!(
        hint.contains(&format!("oprobe show {id} --detail")),
        "{hint}"
    );
}

/// 3 % of requests wait 400 ms: stragglers, cut by TailCutLayer (with a short re-issue
/// backoff) for more goodput.
#[test]
fn stragglers_are_cut() {
    let env = Env::new();
    let r = env.run_finding(&["lab://stragglers", "-d", "2s"], "tail_stragglers");
    check_finding(&r, "tail_stragglers", Some("layers.tail_cut"));
    let p = env.prove(r["run"]["id"].as_str().unwrap(), "tail_stragglers", &[]);
    assert!(
        p["change"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "layers.tail_cut=on"),
        "{p:#}"
    );
    improved(&p);
}

/// One object GET in 50 stalls 2.5 s halfway through its body: hung requests, cut by an I/O
/// timeout and retried at once (OpenDAL's first backoff, 1 s, is as long as a trial: the cut
/// alone frees no worker within it).
#[test]
fn hung_gets_are_cut_by_an_io_timeout() {
    let env = Env::new();
    let r = env.run_finding(&["lab://hang", "-d", "5s"], "hung_requests");
    check_finding(&r, "hung_requests", Some("layers.timeout.io"));
    // Prove's own window: twice the hang, so that a trial without the timeout pays the whole
    // hang (macOS CI: 1 s trials against 3 s hangs cut both arms short, and nothing showed).
    let id = r["run"]["id"].as_str().unwrap();
    let p = env.json(&["prove", id, "hung_requests", "--pairs", "6"]);
    let notes = p["notes"].to_string();
    assert!(notes.contains("twice the longest hang"), "{notes}");
    let change = p["change"].to_string();
    assert!(change.contains("layers.retry.min_delay="), "{p:#}");
    let ms = crate::millis(&sized(&p));
    assert!(
        ms < 2500,
        "sized {ms} ms: a timeout must cut the 2.5 s stall"
    );
    improved(&p);
}

/// `250ms`, `2s` → milliseconds.
fn millis(v: &str) -> u64 {
    match v.strip_suffix("ms") {
        Some(n) => n.parse().unwrap(),
        None => (v.trim_end_matches('s').parse::<f64>().unwrap() * 1000.0) as u64,
    }
}

/// An operator with keep-alive off opens a connection for every request, and each one costs
/// a 20 ms handshake: `cold_connections` names `http.keep_alive`, and turning it on proves out.
/// The handshake keeps the dials to a few hundred a second: against `lab://clean` thousands a
/// second ran macOS out of ephemeral ports (TIME_WAIT), and a baseline trial finished nothing.
#[test]
fn a_pool_without_keep_alive_is_cold() {
    let env = Env::new();
    let r = env.run_finding(
        &[
            "lab://dial?proto=https",
            "-d",
            "2s",
            "--set",
            "http.keep_alive=false",
        ],
        "cold_connections",
    );
    let f = check_finding(&r, "cold_connections", Some("http.keep_alive"));
    assert!(
        f["evidence"]["values"]["reuse_ratio"].as_f64().unwrap() < 0.1,
        "{f:#}"
    );
    let p = env.prove(r["run"]["id"].as_str().unwrap(), "cold_connections", &[]);
    assert_eq!(
        p["change"],
        serde_json::json!(["http.keep_alive=on"]),
        "{p:#}"
    );
    improved(&p);
}

/// The service closes every connection after one response (`Connection: close`) while the
/// client keeps them alive: the pool churns, and no client setting holds a connection the
/// server drops. `cold_connections` says so instead of naming HTTP/2 (the lab would serve h2
/// and hide the close), and `prove` refuses it.
#[test]
fn a_service_that_closes_connections_is_not_a_layer() {
    let env = Env::new();
    let r = env.run_finding(&["lab://churn?proto=https", "-d", "2s"], "cold_connections");
    let f = finding(&r, "cold_connections").unwrap();
    assert!(f["remedy"]["path"].is_null(), "{f:#}");
    let text = f["remedy"]["text"].as_str().unwrap();
    assert!(
        text.contains("not a layer") && text.contains("closes"),
        "{text}"
    );
    assert!(
        f["evidence"]["values"]["reuse_ratio"].as_f64().unwrap() < 0.1,
        "{f:#}"
    );
    let id = r["run"]["id"].as_str().unwrap();
    assert_eq!(
        f["remedy"]["next"].as_str().unwrap(),
        format!("oprobe show {id} --detail")
    );
    let e = refused(&env, id, "cold_connections");
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("no operator remedy to prove"),
        "{e:#}"
    );
}

/// Listings of 128 keys a partition, 16 keys a page, on a service where a page costs 25 ms
/// more than a GET: eight pages a listing. `metadata_cost` names `list.limit`, and prove
/// returns it to the service's own page (one page a listing).
#[test]
fn small_list_pages_are_raised() {
    let env = Env::new();
    let r = env.run_finding(
        &["lab://listing", "-d", "2s", "--set", "list.limit=16"],
        "metadata_cost",
    );
    let f = check_finding(&r, "metadata_cost", Some("list.limit"));
    let pages = f["evidence"]["values"]["pages_per_list_mean"]
        .as_f64()
        .unwrap();
    assert!((6.0..=10.0).contains(&pages), "{f:#}");
    let p = env.prove(r["run"]["id"].as_str().unwrap(), "metadata_cost", &[]);
    assert_eq!(p["change"], serde_json::json!(["list.limit=none"]), "{p:#}");
    improved(&p);
}

/// The parquet preset stats each file for its length before it reads the footer: a HEAD
/// before every scan. Skipping it is the application's (a suffix range, a known length), not
/// a layer: `metadata_cost` says so, and `prove` refuses it.
#[test]
fn a_stat_before_every_read_is_named() {
    let env = Env::new();
    let r = env.run_finding(&["lab://parquet", "-d", "2s"], "metadata_cost");
    let f = finding(&r, "metadata_cost").unwrap();
    assert!(f["remedy"]["path"].is_null(), "{f:#}");
    let text = f["remedy"]["text"].as_str().unwrap();
    assert!(
        text.contains("suffix") && text.contains("not a layer"),
        "{text}"
    );
    let id = r["run"]["id"].as_str().unwrap();
    assert_eq!(
        f["remedy"]["next"].as_str().unwrap(),
        format!("oprobe show {id} --detail")
    );
    refused(&env, id, "metadata_cost");
}

/// Small objects read with a Zipf skew: most reads hit a few keys again. `repeated_reads`
/// names `layers.cache` beside the busy client (it counts reads, it does not time them), and
/// prove sizes a memory cache from the reads and proves it.
#[test]
fn re_read_objects_are_cached() {
    let env = Env::new();
    let r = env.run_finding(
        &[
            "lab://clean",
            "--preset",
            "small-files",
            "-d",
            "2s",
            "--set",
            "access=zipf:1.2",
        ],
        "repeated_reads",
    );
    check_finding(&r, "repeated_reads", Some("layers.cache"));
    let p = env.prove(r["run"]["id"].as_str().unwrap(), "repeated_reads", &[]);
    let change = p["change"].to_string();
    assert!(change.contains("layers.cache.memory="), "{p:#}");
    improved(&p);
}

/// Every upload stream is read at 32 MiB/s: a 32 MiB write sent part after part takes a second.
/// `slow_multipart` names `write.concurrent`, and prove sizes it and proves it. The trials run
/// prove's own window, which grows to hold a few of these slow writes (10.0: a 1 s trial
/// finished none, and nothing was judged).
#[test]
fn parts_uploaded_one_by_one_go_concurrent() {
    let env = Env::new();
    let r = env.run_finding(&["lab://uplink", "-d", "4s"], "slow_multipart");
    check_finding(&r, "slow_multipart", Some("write.concurrent"));
    let id = r["run"]["id"].as_str().unwrap();
    let p = env.json(&["prove", id, "slow_multipart", "--pairs", "4"]);
    let notes = p["notes"].to_string();
    assert!(notes.contains("each trial lasts"), "{notes}");
    assert!(sized(&p).parse::<u64>().unwrap() >= 2, "{p:#}");
    improved(&p);
}

/// The same link, 32 MiB written in one PUT: one stream, a second a write. `slow_multipart`
/// names `write.chunk` (the write is split into parts, uploaded at once), and prove sizes the
/// part and proves it.
#[test]
fn a_large_single_put_is_split_into_concurrent_parts() {
    let env = Env::new();
    let mix = r#"[{"op":"write","weight":1,"size":"32MiB"}]"#;
    let r = env.run_finding(
        &["lab://uplink", "-d", "4s", "--set", &format!("mix={mix}")],
        "slow_multipart",
    );
    let f = check_finding(&r, "slow_multipart", Some("write.chunk"));
    assert_eq!(
        f["remedy"]["with"],
        serde_json::json!(["write.concurrent"]),
        "{f:#}"
    );
    let id = r["run"]["id"].as_str().unwrap();
    let p = env.json(&["prove", id, "slow_multipart", "--pairs", "4"]);
    assert!(
        p["change"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "write.concurrent=4"),
        "{p:#}"
    );
    improved(&p);
}

/// Sixteen 16 KiB column chunks in each 24 MiB file, read two at a time: the chunks sit 1.5 MiB
/// apart, beyond OpenDAL's default 1 MiB coalescing gap, so each scan sends about fifteen range
/// requests. (At four at a time and 2 MiB apart the bytes between the chunks took most of the
/// gain: 15 to 25 %, which a noisy macOS machine could not tell from its 15 % noise floor.)
/// `small_ranges` names `read.gap`; prove sizes it and proves it, and says what the
/// fewer requests cost in bytes.
#[test]
fn far_apart_small_ranges_are_coalesced() {
    let env = Env::new();
    let mix = r#"[{"op":"parquet_scan","weight":1,"columns":16,"column_size":"16KiB","footer_size":"16KiB"}]"#;
    let r = env.run_finding(
        &[
            "lab://parquet",
            "--set",
            &format!("mix={mix}"),
            "--objects",
            "8",
            "--object-size",
            "24MiB",
            "--set",
            "read.concurrent=2",
            "-c",
            "2",
            "-d",
            "2s",
        ],
        "small_ranges",
    );
    check_finding(&r, "small_ranges", Some("read.gap"));
    let p = env.prove(r["run"]["id"].as_str().unwrap(), "small_ranges", &[]);
    assert!(p["change"].to_string().contains("read.gap="), "{p:#}");
    let secondary = p["secondary"].as_array().unwrap();
    let per_op = secondary
        .iter()
        .find(|m| m["metric"] == "requests_per_op")
        .unwrap();
    assert!(
        per_op["change"]["high"].as_f64().unwrap() < 0.0,
        "{per_op:#}"
    );
    improved(&p);
}

/// An I/O timeout below the service's 5 ms: every request is cut, and operations fail with
/// `timeout`. `errors` names `layers.timeout.io` and says the timeout cut them (9.x and 10.0
/// said "fix credentials, permissions"). A run that failed nearly every operation is no
/// baseline: `invalid_run` leads, and nothing points at prove.
#[test]
fn a_timeout_shorter_than_the_service_is_named() {
    let env = Env::new();
    let r = env.run_finding(
        &[
            "lab://stragglers",
            "-d",
            "2s",
            "--set",
            "layers.retry=on",
            "--set",
            "layers.timeout.io=4ms",
        ],
        "errors",
    );
    let f = finding(&r, "errors").unwrap();
    assert_eq!(f["remedy"]["path"], "layers.timeout.io", "{f:#}");
    assert!(f["remedy"]["next"].is_null(), "{f:#}");
    let cause = f["cause"].as_str().unwrap();
    assert!(
        cause.contains("the I/O timeout (4ms) cut requests"),
        "{cause}"
    );
    let text = f["evidence"]["text"].as_str().unwrap();
    assert!(text.contains("cut by the I/O timeout"), "{text}");
    assert_eq!(
        r["findings"][0]["code"], "invalid_run",
        "{:#}",
        r["findings"]
    );
}

/// An operation timeout shorter than the service: OpenDAL's `TimeoutLayer` bounds a stat by
/// `layers.timeout.op` (reads, writes and lists by the I/O timeout), so a 15 ms one cuts every
/// stat of a 20 ms service, and the retries pay their backoff before the stat fails. One stat
/// in 150 reads keeps the failures under the 1 % a baseline may have (0.6 %), while each failed
/// stat holds its worker for 1.46 s (four cut attempts, 200 + 400 + 800 ms of backoff): about
/// a fifth of the goodput. `errors` names `layers.timeout.op`; prove sizes it above the service
/// and proves it. (11.0: one stat in 300 cost 5 % here and 8 % on macOS CI, whose noise floor
/// of 14 % left 12 pairs of 2 s trials inconclusive. 12.0: at 100 ms of backoff, half the
/// effect, one trial of 24 that a macOS runner stalled left 12 pairs inconclusive.)
#[test]
fn an_operation_timeout_shorter_than_the_service_is_raised() {
    let env = Env::new();
    let mix = r#"[{"op":"read","weight":150},{"op":"stat","weight":1}]"#;
    let r = env.run_finding(
        &[
            "lab://lossy",
            "--preset",
            "small-files",
            "--objects",
            "64",
            "--object-size",
            "16KiB",
            "-c",
            "16",
            "-d",
            "3s",
            "--set",
            &format!("mix={mix}"),
            "--set",
            "layers.retry=on",
            "--set",
            "layers.retry.min_delay=200ms",
            "--set",
            "layers.timeout.op=15ms",
        ],
        "errors",
    );
    let f = check_finding(&r, "errors", Some("layers.timeout.op"));
    let cause = f["cause"].as_str().unwrap();
    assert!(cause.contains("operation timeout (15ms)"), "{cause}");
    let p = env.prove(
        r["run"]["id"].as_str().unwrap(),
        "errors",
        &["--trial", "3s"],
    );
    let ms = crate::millis(&sized(&p));
    assert!(ms > 20, "sized {ms} ms: above the service's 20 ms");
    assert!(
        p["change"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c.as_str().unwrap().starts_with("layers.timeout.op=")),
        "{p:#}"
    );
    improved(&p);
}

/// A flaky service (4 % 500, 2 % resets) behind an operator that does not retry, or retries
/// zero times: the transient failures reach the application. `errors` names the retry
/// (`layers.retry`, or `layers.retry.max_times`), not "fix credentials, permissions" as 10.0
/// did; with 6 % of operations failed the run is `invalid_run` first.
#[test]
fn transient_failures_that_reach_the_application_name_the_retry() {
    let env = Env::new();
    for (set, path) in [
        ("layers.retry=off", "layers.retry"),
        ("layers.retry.max_times=0", "layers.retry.max_times"),
    ] {
        let r = env.run_finding(
            &[
                "lab://flaky",
                "-d",
                "2s",
                "--set",
                "layers.retry=on",
                "--set",
                set,
            ],
            "errors",
        );
        let f = finding(&r, "errors").unwrap();
        assert_eq!(f["remedy"]["path"], path, "{set}: {f:#}");
        let cause = f["cause"].as_str().unwrap();
        assert!(cause.contains("transient"), "{set}: {cause}");
    }
}

/// Every response stream shares 16 MiB/s: a bandwidth cap, named as such, with the fitted cap
/// in its evidence. OpenDAL's ThrottleLayer only spreads the same bytes over time, so on this
/// read workload no layer lifts the cap (K16: 7.0 named `layers.throttle.bandwidth`) and there
/// is nothing to prove.
#[test]
fn a_shared_bandwidth_cap_on_reads_is_not_a_layer() {
    let env = Env::new();
    // 4 s (9.9 R2): at the cap a 512 KiB read takes ≈250 ms, so 2 s held about 60 reads, and
    // a slow runner (macOS CI) sometimes saw too few for any limit (1 in about 60 runs here).
    let r = env.run_finding(&["lab://bandwidth", "-d", "4s"], "bandwidth_cap");
    let f = finding(&r, "bandwidth_cap").unwrap();
    assert!(f["remedy"]["path"].is_null(), "{f:#}");
    let text = f["remedy"]["text"].as_str().unwrap();
    assert!(text.contains("no layer lifts the cap"), "{text}");
    let id = r["run"]["id"].as_str().unwrap();
    assert_eq!(
        f["remedy"]["next"].as_str().unwrap(),
        format!("oprobe show {id} --detail")
    );
    let bps = f["evidence"]["values"]["fitted_bytes_per_s"]
        .as_f64()
        .unwrap();
    let mib = bps / (1024.0 * 1024.0);
    assert!(
        (12.0..=20.0).contains(&mib),
        "fitted {mib} MiB/s, the lab caps at 16"
    );
}

/// Transient failures that retries recover (`lab://flaky`: 4 % 500s and 2 % connection resets;
/// `lab://noisy`: 5 % random 5xx): an `errors` finding whose remedy is the first retry backoff,
/// with jitter. With every default, `prove` sizes it short and proves `improved` (K1: 7.0
/// named jitter alone at OpenDAL's 1 s backoff, and the prove came out worse).
#[test]
fn retried_transient_failures_prove_a_shorter_backoff() {
    let env = Env::new();
    for scenario in ["lab://flaky", "lab://noisy"] {
        let r = env.run_finding(&[scenario, "-d", "2s"], "errors");
        let f = check_finding(&r, "errors", Some("layers.retry.min_delay"));
        assert_eq!(f["remedy"]["with"][0], "layers.retry.jitter", "{f:#}");
        // The errors finding by name: on a slow machine the random 503s can also rank a
        // throttling finding first.
        let p = env.json(&["prove", r["run"]["id"].as_str().unwrap(), "errors"]);
        assert_eq!(p["finding"], "errors", "{scenario}: {p:#}");
        assert_eq!(p["objective"], "goodput");
        let v = sized(&p);
        let ms: u64 = v.trim_end_matches("ms").parse().unwrap();
        assert!((20..=500).contains(&ms), "{scenario}: sized {v}");
        assert!(
            p["change"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "layers.retry.jitter=on"),
            "{p:#}"
        );
        improved(&p);
    }
}

/// 4 MiB/s per response stream: large reads streamed through one request each are split
/// into concurrent chunked requests. The lab's default workload is that case (8 × 4 MiB read
/// whole, 4 workers). `read.chunk` follows the sized `read.concurrent`: the 4 MiB read split
/// in `n`, at least 256 KiB, a power of two.
#[test]
fn serial_reads_on_a_lossy_link_are_split() {
    let env = Env::new();
    let r = env.run_finding(&["lab://lossy"], "small_ranges");
    check_finding(&r, "small_ranges", Some("read.concurrent"));
    assert_eq!(
        r["findings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["code"] == "small_ranges")
            .unwrap()["remedy"]["with"],
        serde_json::json!(["read.chunk"])
    );
    // 2 s trials (9.12): on macOS CI one 1 s candidate trial lost 0.6 s to a stall of the
    // runner (42 operations against 156–162 in its other trials), and that one trial spread
    // the pairs' noise to ±95 %, too wide to decide in 6 pairs.
    let p = env.prove(
        r["run"]["id"].as_str().unwrap(),
        "small_ranges",
        &["--trial", "2s"],
    );
    let n: u64 = sized(&p).parse().unwrap();
    assert!(n >= 2, "sized {n}");
    let chunk = ((4u64 << 20) / n).max(256 << 10).next_power_of_two();
    let chunk = if chunk >= 1 << 20 {
        format!("{}MiB", chunk >> 20)
    } else {
        format!("{}KiB", chunk >> 10)
    };
    let change: Vec<&str> = p["change"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    assert!(
        change.contains(&format!("read.concurrent={n}").as_str())
            && change.contains(&format!("read.chunk={chunk}").as_str()),
        "{p:#}"
    );
    improved(&p);
}

/// Parquet-like scans (a HEAD, a footer, four column ranges): on OpenDAL's defaults the
/// ranges are fetched one after another, so `read.concurrent` is the remedy.
///
/// The lab's default of six workers: with four ranges in flight each they reach the lab's limit
/// of 24 requests in flight and never cross it, so this proof is about the ranges alone. 9.2's
/// default of eight could cross it (8 × 4 = 32) whenever the workers scanned in step: on macOS
/// CI every candidate trial then began with eight 503s and a second of backoff each, and the
/// proof was, rightly, inconclusive over `--max-throttle`. The limit has its own test below.
#[test]
fn parquet_ranges_are_fetched_concurrently() {
    let env = Env::new();
    let r = env.run_finding(
        &["lab://parquet", "-d", "2s", "--set", "warmup=300ms"],
        "small_ranges",
    );
    check_finding(&r, "small_ranges", Some("read.concurrent"));
    let p = env.prove(r["run"]["id"].as_str().unwrap(), "small_ranges", &[]);
    let n: u64 = sized(&p).parse().unwrap();
    assert!(n >= 2, "sized {n}");
    improved(&p);
}

/// Scans with four ranges in flight each, from twice as many workers as the lab's limit of 24
/// requests in flight lets through: the limit is found and the cap is sized at it.
///
/// The workers sleep a second after a 503, so the limit is crossed in bursts and stays mostly
/// empty: the buckets that fit those bursts ask for a fraction of what 24 in flight carry, and
/// restate the limit (`limits::little_matches`).
#[test]
fn parquet_scans_over_the_inflight_limit_are_capped() {
    let env = Env::new();
    let r = env.run_finding(
        &[
            "lab://parquet",
            "-d",
            "2s",
            "--set",
            "warmup=300ms",
            "-c",
            "24",
            "--set",
            "read.concurrent=4",
        ],
        "throttling",
    );
    check_finding(&r, "throttling", Some("layers.concurrent_limit.http"));
    let p = env.prove(
        r["run"]["id"].as_str().unwrap(),
        "throttling",
        &["--objective", "p99"],
    );
    let n: u64 = sized(&p).parse().unwrap();
    assert!(
        (16..=26).contains(&n),
        "sized {n}, the lab throttles above 24"
    );
    improved(&p);
}

/// No fault: no limit is invented, and the headline points at no command that would refuse
/// the run (K2-5: it said "prove sizes a change", and `prove` has nothing to prove here).
#[test]
fn a_clean_lab_gets_no_invented_limit() {
    let env = Env::new();
    let v = env.json(&["run", "lab://clean", "-d", "2s"]);
    let r = &v["runs"][0]["report"];
    for f in r["findings"].as_array().unwrap() {
        let code = f["code"].as_str().unwrap();
        assert!(
            !["throttling", "rate_limit", "key_limit", "bandwidth_cap"].contains(&code),
            "invented `{code}`: {f:#}"
        );
    }
    let h = r["verdict"]["headline"].as_str().unwrap();
    assert!(
        !h.contains("concurrency") && !h.contains("run at") && !h.contains("prove"),
        "{h}"
    );
    // Nothing was throttled, and no confidence is claimed for a limit model.
    assert_eq!(r["resilience"]["throttled_responses_count"], 0);
    for h in r["capacity"]["hypotheses"].as_array().unwrap() {
        if h["selected"] == true && h["kind"] != "none" && h["kind"] != "client_bound" {
            assert_ne!(h["confidence"], "high", "{h}");
        }
    }
}

/// Every lab but `clean` and `queueing` shows its fault on its default workload: `oprobe run
/// lab://NAME` with no flag names the finding the lab is for (docs/cli.md lists them). 10.1's
/// `lossy`, `dial` and `listing` found nothing until a flag set up the case. `queueing` shows
/// its fault only when the load varies (`a_service_that_queues_is_found_when_the_load_varies`);
/// `uplink`'s `slow_multipart` needs a 4 s window to outweigh `client_bound` on a loaded runner
/// (the `slow_multipart` tests run it so); `clean` has none.
///
/// One test per lab (`default_workload_shows_its_fault::NAME`; 11.1): a failure names its lab,
/// CI's lab shards can balance them, and one lab's marginal run no longer hides behind the
/// others in a 150 s test.
mod default_workload_shows_its_fault {
    macro_rules! labs {
        ($($lab:ident => $code:literal),* $(,)?) => {$(
            #[test]
            fn $lab() {
                super::Env::new().run_finding(&[concat!("lab://", stringify!($lab))], $code);
            }
        )*};
    }

    labs! {
        demo => "tail_stragglers",
        throttle => "throttling",
        stragglers => "tail_stragglers",
        lossy => "small_ranges",
        flaky => "errors",
        parquet => "small_ranges",
        ratelimit => "rate_limit",
        hotkey => "key_limit",
        bandwidth => "bandwidth_cap",
        timevarying => "rate_limit",
        noisy => "errors",
        hang => "hung_requests",
        dial => "cold_connections",
        churn => "cold_connections",
        listing => "metadata_cost",
    }
}

/// `oprobe prove ID CODE`, refused: the error.
fn refused(env: &Env, id: &str, code: &str) -> Value {
    let o = Command::new(env!("CARGO_BIN_EXE_oprobe"))
        .env("OPROBE_DATA_DIR", env.path("data"))
        .env("OPROBE_CONFIG", env.path("config.toml"))
        .args(["prove", id, code, "-o", "json"])
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
    serde_json::from_slice::<Value>(&o.stdout).unwrap()["error"].clone()
}

/// `lab://queueing` serves four requests at once and queues the rest, rejecting none: that
/// is a finding (T5: 9.2's test asserted that there was none). It shows when the load
/// varies: here an open loop that alternates between 40 and 380 arrivals a second, a tenth
/// and nineteen twentieths of the 400 the lab serves, so the requests in flight go from one
/// to many times the four served. Its remedy is advice (K3-8): `next` shows the evidence and
/// `prove` refuses it.
///
/// The finding reads the requests' timing alone, so it is not made of a run whose client
/// was itself saturated (a CPU at its limit, or a scheduler that lagged by more than a tenth
/// of the requests): such a run says `client_bound`, and this test accepts exactly that.
#[test]
fn a_service_that_queues_is_found_when_the_load_varies() {
    let env = Env::new();
    let v = env.json(&[
        "run",
        "lab://queueing",
        "-d",
        "4s",
        "--set",
        "shape=step:40,380/1s",
    ]);
    let r = &v["runs"][0]["report"];
    let id = r["run"]["id"].as_str().unwrap();
    assert_eq!(r["resilience"]["throttled_responses_count"], 0);
    for code in ["rate_limit", "key_limit", "bandwidth_cap", "errors"] {
        assert!(finding(r, code).is_none(), "invented `{code}`");
    }
    if r["self"]["client_saturated"] == true {
        assert!(finding(r, "client_bound").is_some(), "{:#}", r["findings"]);
        return;
    }
    let f = finding(r, "throttling").unwrap_or_else(|| {
        panic!(
            "no queueing finding: {:#}\n{:#}\n{:#}",
            r["findings"], r["capacity"]["hypotheses"], r["self"]
        )
    });
    assert!(finding(r, "client_bound").is_none(), "{:#}", r["findings"]);
    assert!(
        f["cause"].as_str().unwrap().contains("queues the rest"),
        "{f:#}"
    );
    let servers = f["evidence"]["values"]["fitted_inflight_count"]
        .as_f64()
        .unwrap();
    assert!(
        (2.0..=8.0).contains(&servers),
        "{servers}, the lab serves 4 at once"
    );
    // Advice: no path, a `next` that shows the evidence, and a prove that says why not.
    assert!(f["remedy"]["path"].is_null(), "{f:#}");
    assert_eq!(
        f["remedy"]["next"].as_str().unwrap(),
        format!("oprobe show {id} --detail")
    );
    let e = refused(&env, id, "throttling");
    let msg = e["message"].as_str().unwrap();
    assert!(msg.contains("no operator remedy to prove"), "{e:#}");
    assert!(
        e["hint"]
            .as_str()
            .unwrap()
            .contains(&format!("oprobe show {id} --detail")),
        "{e:#}"
    );
}

/// The same lab under a steady closed loop varies no load: no limit is asserted, and the
/// headline says how to vary it instead of pointing at `prove` (K2-5).
#[test]
fn a_steady_run_of_a_queueing_service_says_how_to_vary_the_load() {
    let env = Env::new();
    let v = env.json(&["run", "lab://queueing", "-d", "2s"]);
    let r = &v["runs"][0]["report"];
    for code in ["throttling", "rate_limit", "key_limit", "bandwidth_cap"] {
        assert!(
            finding(r, code).is_none(),
            "invented `{code}`: {:#}",
            r["findings"]
        );
    }
    let h = r["verdict"]["headline"].as_str().unwrap();
    assert!(!h.contains("prove") && !h.contains("Inconclusive"), "{h}");
    if r["findings"].as_array().unwrap().is_empty() {
        assert!(h.contains("The load was not varied"), "{h}");
        // One next step (9.8 U1): the run's own at a higher load, or a ramp when it has none.
        assert!(
            h.contains("the next step runs it at a higher load") || h.contains("--set shape=ramp:"),
            "{h}"
        );
    }
}

/// The first impression (6.3): `oprobe demo`, then `oprobe prove last` with every default — the
/// top finding's remedy, the default objective (goodput) and no budget flag — proves
/// `improved`, within `--max-throttle` (7.0: the lab's in-flight limit leaves room for the
/// stragglers' re-issues, on any machine: `lab::DEMO_CONCURRENCY`).
///
/// One request in 40 of the lab is a straggler, by count: every run has them, and they are
/// the top finding unless the client's CPU is itself at its limit — the run then leads with
/// `client_bound`, says so, and the stragglers (250 ms against a lag of a few) are kept below
/// it and proved by name. A scheduler that lagged while the CPU had room is a caveat under
/// them (U4, 11.1).
#[test]
fn the_demo_proves_its_top_finding() {
    let env = Env::new();
    let r = env.json(&["demo"])["runs"][0]["report"].clone();
    assert!(
        finding(&r, "tail_stragglers").is_some(),
        "{:#}",
        r["findings"]
    );
    let saturated = r["self"]["client_saturated"] == true
        && r["self"]["cpu_ratio"].as_f64().unwrap_or(0.0) >= CLIENT_BOUND_CPU_RATIO;
    let top = &r["findings"][0];
    assert_eq!(
        top["code"],
        if saturated {
            "client_bound"
        } else {
            "tail_stragglers"
        },
        "{:#}",
        r["findings"]
    );
    // Sixteen workers never reach the lab's limit of 40 in flight.
    assert!(finding(&r, "throttling").is_none(), "{:#}", r["findings"]);
    let started = std::time::Instant::now();
    let p = if saturated {
        env.json(&["prove", "last", "tail_stragglers"])
    } else {
        env.json(&["prove", "last"])
    };
    assert_eq!(p["finding"], "tail_stragglers", "{p:#}");
    assert_eq!(p["objective"], "goodput");
    // Proven, and within --max-throttle (design 7 A2): the lab leaves room for the re-issues.
    improved(&p);
    let ratio = |kind: &str| {
        let ts: Vec<&Value> = p["trials"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["kind"] == kind)
            .collect();
        let n = |k: &str| ts.iter().map(|t| t[k].as_u64().unwrap()).sum::<u64>();
        n("throttled_count") as f64 / n("requests_count").max(1) as f64
    };
    assert!(
        ratio("candidate") <= p["max_throttle_ratio"].as_f64().unwrap(),
        "{p:#}"
    );
    eprintln!(
        "demo → prove last: {} in {:.0} s ({} pairs)",
        p["objective_delta"]["estimate"],
        started.elapsed().as_secs_f64(),
        p["pairs_count"]
    );
}

/// W1 (11.0): the proof a run offers keeps the remedy of the lab's own fault. 10.1 took the
/// first provable finding: a low-confidence `throttling` on `lab://noisy` (its fault is
/// errors), and splitting loopback reads at ~2 GB/s per stream on `lab://uplink` (its fault is
/// the uploads). Since 14.0 it tries every remedy; what the fault is not, it drops.
#[test]
fn the_proof_a_run_offers_is_its_labs_fault() {
    let env = Env::new();
    for (lab, want) in [("noisy", "errors"), ("uplink", "slow_multipart")] {
        let out = env.json(&["run", &format!("lab://{lab}")]);
        let p = env.whole(&out);
        assert!(
            kept(&p).iter().any(|s| s["finding"] == want),
            "lab://{lab}: want the remedy of {want} kept: {:#}",
            p["steps"]
        );
        improved(&p);
    }
}

/// The steps a proof of the whole operator kept.
fn kept(p: &Value) -> Vec<&Value> {
    p["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["outcome"] == "kept")
        .collect()
}

impl Env {
    /// The proof of the whole operator that `run`'s output (`oprobe run … -o json`) names as
    /// its next step, run exactly as printed.
    fn whole(&self, run: &Value) -> Value {
        let id = run["runs"][0]["report"]["run"]["id"].as_str().unwrap();
        let next = run["next"][0]["cli"].as_str().unwrap_or_default();
        assert_eq!(next, format!("oprobe prove {id}"), "{:#}", run["next"]);
        self.json(&["prove", id])
    }
}

/// 14.0: a lab with several faults ends in one operator that is proven as a whole, and is no
/// worse than the main cause's remedy alone: each remedy kept is proven against the ones before. `lab://demo` has stragglers (its main cause) and,
/// once they are cut, the 1 s backoff of the cut requests; the parquet scans run into the
/// limit of 24 in flight, whose cap is what makes the rest worth measuring.
#[test]
fn stragglers_and_a_slow_retry_end_in_one_operator_proven_as_a_whole() {
    whole_operator(&["run", "lab://demo"], "tail_stragglers");
}

#[test]
fn a_limit_and_serial_ranges_end_in_one_operator_proven_as_a_whole() {
    whole_operator(
        &["run", "lab://parquet", "-c", "48", "-d", "5s"],
        "throttling",
    );
}

fn whole_operator(args: &[&str], main: &str) {
    let env = Env::new();
    let run = env.json(args);
    let p = env.whole(&run);
    // The cap of a limit can cost a few percent of goodput for a p99 seven times lower: the
    // proof then says `trade_off` (design v14).
    if p["verdict"] == "trade_off" && main == "throttling" {
        trade_off_on_goodput(&p);
    } else {
        improved(&p);
    }
    let kept = kept(&p);
    assert_eq!(kept[0]["finding"], main, "{:#}", p["steps"]);
    // Each step is explained: why it was kept or dropped, and where its time went.
    for s in p["steps"].as_array().unwrap() {
        assert!(!s["why"].as_str().unwrap().is_empty(), "{s:#}");
    }
    assert!(!p["stages"].as_array().unwrap().is_empty(), "{p:#}");
    // No remedy makes the operator worse than the ones before it. Each proof alternates its two
    // arms, so the arms of one proof compare; trials of two proofs, minutes apart, also hold
    // what the machine did in between (macOS CI: p99 161 ms, then 202 ms).
    let of = |proof: &Value, arm: &str, metric: &str| {
        let mut v: Vec<f64> = proof["trials"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["kind"] == arm)
            .map(|t| t[metric].as_f64().unwrap())
            .collect();
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    for proof in kept.iter().copied().chain([&p]) {
        let pair = |metric| {
            (
                of(proof, "baseline", metric),
                of(proof, "candidate", metric),
            )
        };
        let (g0, g1) = pair("goodput_ops_per_s");
        let (l0, l1) = pair("p99_ms");
        let what = format!("{args:?}: {}\n{:#}", proof["finding"], p["steps"]);
        assert!(g1 >= 0.85 * g0, "goodput {g0} then {g1}: {what}");
        assert!(l1 <= 1.25 * l0, "p99 {l0} ms then {l1} ms: {what}");
    }
    // One diff holds every change that was kept.
    let toml = p["diff"]["toml"].as_str().unwrap();
    for s in &kept {
        for c in s["change"].as_array().unwrap() {
            let path = c.as_str().unwrap().split('=').next().unwrap();
            assert!(toml.contains(path.rsplit('.').next().unwrap()), "{toml}");
        }
    }
}

impl Env {
    /// `oprobe ARGS` as a person reads it: the text on stdout.
    fn text(&self, args: &[&str]) -> String {
        let o: Output = Command::new(env!("CARGO_BIN_EXE_oprobe"))
            .env("OPROBE_DATA_DIR", self.path("data"))
            .env("OPROBE_CONFIG", self.path("config.toml"))
            .env_remove("OPROBE_OUTPUT")
            .env("COLUMNS", "400")
            .args(["--color", "never", "-q"])
            .args(args)
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(
            o.status.code().is_some_and(|c| c == 0 || c == 3),
            "oprobe {args:?} failed: {}\n{out}",
            String::from_utf8_lossy(&o.stderr)
        );
        out
    }
}

/// No `next` of `v` (a command result's JSON) proves anything.
fn nothing_to_prove(v: &Value) {
    let next = v["next"].as_array().unwrap();
    assert!(
        next.iter()
            .all(|n| !n["cli"].as_str().unwrap().starts_with("oprobe prove")),
        "{:#}",
        v["next"]
    );
}

/// 11.1 M2 "the loop closes": demo → prove → `--save op.toml` → the saved operator run on the
/// demo's workload → "verified: matches the proof" → nothing left to prove, in JSON and in
/// text. 11.0 never verified the demo's own remedy (U1: the warm-up `tail_cut` forces made it
/// another workload), the text prove named no next step (U3), a proved run offered the same
/// prove again (U13), and a verified run still offered to prove the remedy it ran (U2).
#[test]
fn the_demo_loop_ends_verified_with_nothing_left_to_prove() {
    let env = Env::new();
    let demo = env.json(&["demo"]);
    let r = &demo["runs"][0]["report"];
    let base = r["run"]["id"].as_str().unwrap().to_owned();
    assert!(
        finding(r, "tail_stragglers").is_some(),
        "{:#}",
        r["findings"]
    );
    let op = env.path("op.toml");
    let op_s = op.to_str().unwrap();
    let p = env.json(&["prove", &base, "tail_stragglers", "--save", op_s]);
    improved(&p);
    assert_eq!(p["saved_to"].as_str(), Some(op_s), "{p:#}");
    // The next step runs the saved operator on the run's workload.
    let next = &p["next"][0];
    assert_eq!(next["title"], "profile the saved operator", "{p:#}");
    let cli = next["cli"].as_str().unwrap().to_owned();
    assert!(cli.starts_with("oprobe run "), "{cli}");
    assert!(cli.contains("op.toml"), "{cli}");
    // U3: the text says it too, as the JSON does.
    let prove_id = p["prove_id"].as_str().unwrap();
    let shown = env.text(&["show", prove_id]);
    assert!(shown.contains(&format!("next: {cli}")), "{shown}");
    // U13: the proved (and saved) run offers the verifying run, not the same prove again.
    let proved = env.json(&["show", &base]);
    assert_eq!(proved["case"]["state"], "saved", "{:#}", proved["case"]);
    assert_eq!(
        proved["next"][0]["cli"],
        cli.as_str(),
        "{:#}",
        proved["next"]
    );
    nothing_to_prove(&proved);
    let proved_text = env.text(&["show", &base]);
    assert!(!proved_text.contains("next: oprobe prove"), "{proved_text}");
    // The verifying run: the command exactly as printed.
    let argv: Vec<String> = next["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(argv[..2], ["oprobe", "run"]);
    let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
    // One run is compared with one other, some 20 s older: one whose client stood still, or
    // that varied as one run does, says it cannot tell, and to run it again (13.0: 12.0 called
    // it short of the proof). So this runs it again, as its user would.
    let mut v = env.json(&args);
    for _ in 0..2 {
        if v["runs"][0]["verified"]["held"] != "unclear" {
            break;
        }
        eprintln!("cannot tell: {:#}", v["runs"][0]["verified"]);
        v = env.json(&args);
    }
    let run = &v["runs"][0];
    let ver = &run["verified"];
    assert_eq!(ver["prove_id"], p["prove_id"], "{:#}", run);
    assert_eq!(ver["baseline_run_id"], base.as_str(), "{ver:#}");
    assert!(
        ["within", "beyond"].contains(&ver["held"].as_str().unwrap()),
        "the saved operator holds the proof: {ver:#}"
    );
    // U2: nothing left to prove, in the brief's findings and in `next`.
    nothing_to_prove(&v);
    for f in run["brief"]["findings"].as_array().unwrap() {
        let cli = f["next"]["cli"].as_str().unwrap_or_default();
        assert!(
            !(cli.starts_with("oprobe prove") && f["code"] == "tail_stragglers"),
            "{f:#}"
        );
    }
    // The verifying run reads the same in `show`, in text and in JSON.
    let id = run["run_id"].as_str().unwrap();
    let shown = env.json(&["show", id]);
    assert_eq!(shown["verified"]["prove_id"], p["prove_id"], "{shown:#}");
    nothing_to_prove(&shown);
    let text = env.text(&["show", id]);
    assert!(text.contains("verified: "), "{text}");
    assert!(!text.contains("next: oprobe prove"), "{text}");
    // The baseline's case ends verified, and offers no prove of what it verified.
    let done = env.json(&["show", &base]);
    assert_eq!(done["case"]["state"], "verified", "{:#}", done["case"]);
    nothing_to_prove(&done);
    let done_text = env.text(&["show", &base]);
    assert!(done_text.contains("case: verified"), "{done_text}");
    assert!(!done_text.contains("next: oprobe prove"), "{done_text}");
}

/// The client's CPU share at which `client_bound` leads (`analysis::limits::CLIENT_BOUND_RATIO`).
const CLIENT_BOUND_CPU_RATIO: f64 = 0.85;

/// The run's lead is not a lagging scheduler (§2, 11.1): `client_bound` leads only when the
/// client's CPU is at its limit, and a lag that leads alone has its own remedy, with no
/// hardware in it and no `next` back to the page that shows it.
fn not_led_by_a_lag(r: &Value) {
    let f = r["findings"].as_array().unwrap();
    let cpu = r["self"]["cpu_ratio"].as_f64().unwrap_or(0.0);
    for (i, x) in f.iter().enumerate() {
        let lag = x["cause"]
            .as_str()
            .is_some_and(|c| c.contains("fell behind its own clock"));
        if x["code"] != "client_bound" || !lag || cpu >= CLIENT_BOUND_CPU_RATIO {
            continue;
        }
        assert!(
            i == f.len() - 1,
            "a lag leads other findings: {f:#?}\nself {}",
            r["self"]
        );
        let remedy = x["remedy"]["text"].as_str().unwrap();
        assert!(!remedy.contains("cores"), "{remedy}");
        assert!(x["remedy"]["next"].is_null(), "{x:#}");
        if f.len() > 1 {
            assert_eq!(x["severity"], "info", "{x:#}");
        }
    }
}

/// §2 (11.1): on a busy machine (CI, a laptop building beside the run; measured on 3 cores
/// with CPU hogs) each lab still names its own fault, and a lag the requests dwarf is no
/// saturation. 11.0 read a fixed 5 ms of scheduling lag as a saturated client: `client_bound`
/// led `lab://clean`, the demo and `lab://uplink`, and dropped `metadata_cost` from
/// `lab://listing --rate 100` (C1).
#[test]
fn each_lab_names_its_own_fault_beside_a_lagging_client() {
    let env = Env::new();
    // No fault: nothing but, on a machine that held the client's threads, the lag itself.
    let r = env.json(&["run", "lab://clean", "-d", "2s"])["runs"][0]["report"].clone();
    for f in r["findings"].as_array().unwrap() {
        assert_eq!(f["code"], "client_bound", "{:#}", r["findings"]);
    }
    not_led_by_a_lag(&r);
    // The uploads' parts take a quarter second: no lag of a busy machine reaches a tenth.
    let r = env.run_finding(&["lab://uplink", "-d", "4s"], "slow_multipart");
    not_led_by_a_lag(&r);
    // Listings that walk eight pages, from an open loop that fell behind them: the count
    // leads, whatever the workers did.
    let r = env.run_finding(
        &["lab://listing", "-d", "4s", "--rate", "100"],
        "metadata_cost",
    );
    assert_eq!(
        r["findings"][0]["code"], "metadata_cost",
        "{:#}",
        r["findings"]
    );
    not_led_by_a_lag(&r);
    // The queueing lab at its next step's load: 64 workers wait ~120 ms for 4 servers.
    let r =
        env.json(&["run", "lab://queueing", "-d", "4s", "-c", "64"])["runs"][0]["report"].clone();
    assert!(
        r["self"]["client_saturated"] == false
            || r["self"]["cpu_ratio"].as_f64().unwrap_or(0.0) >= 0.9,
        "a lag beside requests of {} ms: {}",
        r["summary"]["latency"]["p50_ms"],
        r["self"]
    );
    not_led_by_a_lag(&r);
}
