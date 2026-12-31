//! A production trace (design v6 §2: one layer, one file): an application embeds the
//! `oprobe-trace` layer on its own operator, saves the profile, and `oprobe show FILE` opens it
//! like a run, honest about what it is; `oprobe prove FILE` refuses it.

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use opendal::layers::RetryLayer;
use oprobe::lab::{LabConfig, LabServer};
use serde_json::Value;

fn oprobe(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oprobe"))
        .env("OPROBE_DATA_DIR", dir.join("data"))
        .env("OPROBE_CONFIG", dir.join("config.toml"))
        .env_remove("OPROBE_OUTPUT")
        .args(["--color", "never"])
        .args(args)
        .output()
        .unwrap()
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "not one JSON document ({e}): {}\n{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    })
}

fn validate(name: &str, v: &Value) {
    let schema = oprobe::cli::schema::schema(name).unwrap();
    // A schema that carries a report refers to `report.json`: resolved here, offline.
    let report = oprobe::cli::schema::schema("report").unwrap();
    let registry = jsonschema::Registry::new()
        .add(oprobe::cli::schema::id_of("report"), report)
        .unwrap()
        .prepare()
        .unwrap();
    let validator = jsonschema::options()
        .offline()
        .with_registry(&registry)
        .build(&schema)
        .unwrap();
    let errors: Vec<String> = validator.iter_errors(v).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "{name}: {errors:#?}");
}

/// The application: an S3 operator on the lab with `faults`, the trace layer applied first and
/// a retry layer above it reporting to the trace, as `docs/embedding.md` says; `reads` passes
/// over 30 objects.
async fn traced_workload(
    path: &Path,
    faults: LabConfig,
    cfg: oprobe::trace::Config,
    reads: usize,
) -> u64 {
    traced_workload_with(path, faults, cfg, reads, 0).await
}

/// [`traced_workload`], then `missing` stats of keys that do not exist (each a failed
/// operation, as an application checking for a key sees it).
async fn traced_workload_with(
    path: &Path,
    faults: LabConfig,
    cfg: oprobe::trace::Config,
    reads: usize,
    missing: usize,
) -> u64 {
    traced_workload_saved(path, faults, cfg, reads, missing, true).await
}

/// [`traced_workload_with`], saved with its rows (`Handle::save`) or as aggregates only
/// (`Snapshot::save`).
async fn traced_workload_saved(
    path: &Path,
    faults: LabConfig,
    cfg: oprobe::trace::Config,
    reads: usize,
    missing: usize,
    rows: bool,
) -> u64 {
    let lab = LabServer::spawn("127.0.0.1:0", faults)
        .await
        .expect("lab starts");
    let opts = [
        ("bucket", "app-bucket"),
        ("root", "/prod"),
        ("region", "us-east-1"),
        ("endpoint", lab.endpoint_url.as_str()),
        ("access_key_id", "oprobe-lab"),
        ("secret_access_key", "oprobe-lab-secret"),
        ("disable_config_load", "true"),
    ];
    let (layer, handle) = oprobe::trace::layer(cfg.proxy(None));
    assert!(handle.transport_error().is_none());
    opendal::install_default();
    let op = opendal::Operator::via_iter("s3", opts.map(|(k, v)| (k.to_owned(), v.to_owned())))
        .unwrap()
        .layer(layer)
        .layer(
            RetryLayer::default()
                .with_min_delay(Duration::from_millis(5))
                .with_max_delay(Duration::from_millis(20))
                .with_max_times(6)
                .with_notify(handle.retry_notify()),
        );
    for i in 0..30 {
        op.write(&format!("logs/k{i}"), vec![7u8; 4096])
            .await
            .unwrap();
    }
    for _ in 0..reads {
        for i in 0..30 {
            assert_eq!(op.read(&format!("logs/k{i}")).await.unwrap().len(), 4096);
        }
    }
    for i in 0..10 {
        op.stat(&format!("logs/k{i}")).await.unwrap();
    }
    for i in 0..missing {
        assert!(op.read(&format!("logs/missing{i}")).await.is_err());
        // An answer, not a failure (18.3): twenty of them never make an `errors` finding.
        for n in 0..20 {
            assert!(!op.exists(&format!("logs/absent{n}")).await.unwrap());
        }
    }
    if rows {
        handle.save(path).unwrap();
    } else {
        handle.snapshot().save(path).unwrap();
    }
    lab.requests_served()
}

#[tokio::test(flavor = "multi_thread")]
async fn show_opens_a_production_trace_and_prove_refuses_it() {
    let dir = tempfile::tempdir().unwrap();
    // Not a `.json`: the file is recognised by its content.
    let file = dir.path().join("prod.oprobe");
    let throttle = LabConfig {
        throttle_every_n_requests: Some(5),
        throttle_status_code: 503,
        ..Default::default()
    };
    let served = traced_workload(&file, throttle, oprobe::trace::Config::default(), 2).await;
    let text = std::fs::read_to_string(&file).unwrap();
    // Keys are hashed (docs/privacy.md): the first path segment, never the key.
    assert!(!text.contains("logs/k1"), "a key is in the file");
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["format"], "oprobe.trace/11");
    assert_eq!(doc["service"]["scheme"], "s3");
    assert_eq!(doc["service"]["name"], "app-bucket");
    assert_eq!(doc["service"]["http_version"], "auto");
    assert_eq!(doc["service"]["keep_alive"], true);
    let reqs_in_file = doc["rows"]["reqs"].as_array().unwrap().len() as u64;
    let f = file.to_str().unwrap();

    // JSON: a schema-valid report that says it is a trace.
    let o = oprobe(dir.path(), &["show", f, "-o", "json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v = json(&o);
    let r = &v["report"];
    validate("report", r);
    assert_eq!(r["run"]["source"], "trace");
    assert_eq!(r["run"]["label"], f);
    assert!(r["target"]["endpoint"].is_null(), "no endpoint is guessed");
    assert_eq!(r["workload"]["preset"], "");
    assert!(r["workload"]["mix"].as_array().unwrap().is_empty());
    assert_eq!(r["target"]["scheme"], "s3");
    assert_eq!(r["spec"]["operator_ref"], "s3://app-bucket/prod");
    // Every request the application made is counted, under the operation that issued it: 30
    // writes, 60 reads and 10 stats, each with its retries (design v7 B1).
    let requests = r["connections"]["requests_count"].as_u64().unwrap();
    assert_eq!(requests, served, "the lab served every traced request");
    assert_eq!(r["summary"]["ops_count"].as_u64().unwrap(), 100);
    assert!(requests > 100, "retried requests: {requests}");
    assert_eq!(r["summary"]["failed_ops_count"].as_u64().unwrap(), 0);
    let verbs: Vec<&str> = r["verbs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["verb"].as_str().unwrap())
        .collect();
    for v in ["read.full", "write", "stat"] {
        assert!(verbs.contains(&v), "{v}: {verbs:?}");
    }
    // The retry layer reported its retries, attributed to their operations.
    let retries = r["resilience"]["retries_count"].as_u64().unwrap();
    assert_eq!(retries, requests - 100, "every extra request is a retry");
    assert!(r["resilience"]["retry_backoff_ms"].as_f64().unwrap() > 0.0);
    // Hot keys and prefixes from the operations, with hashed keys.
    let hot = r["dimensions"]["hot_keys"].as_array().unwrap();
    assert!(!hot.is_empty());
    assert!(
        hot.iter()
            .all(|k| k["key"].as_str().unwrap().starts_with("logs/#")),
        "{hot:#?}"
    );
    assert_eq!(r["dimensions"]["prefixes"][0]["key"], "logs/");
    let api_total: u64 = r["apis"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["requests_count"].as_u64().unwrap())
        .sum();
    assert_eq!(api_total, requests);
    assert_eq!(v["requests_count"].as_u64().unwrap(), reqs_in_file);
    assert_eq!(reqs_in_file, requests, "nothing was sampled away");
    assert_eq!(
        v["ops_count"], 100,
        "an embedder's trace has operation rows"
    );
    assert!(r["summary"]["latency"]["p50_ms"].as_f64().unwrap() > 0.0);
    // Requests are no longer counted as operations.
    assert!(
        !r["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().starts_with("production trace:")),
        "{:#}",
        r["warnings"]
    );
    // The lab throttled every 5th request: the trace says so, and the next step drives a run.
    let throttled = r["resilience"]["throttled_responses_count"]
        .as_u64()
        .unwrap();
    assert!(throttled >= requests / 6, "{throttled} of {requests}");
    let findings = r["findings"].as_array().unwrap();
    // Which finding carries the 503s is not this test's subject: a 503 on every fifth request
    // follows neither the load, the rate nor the keys, so on one machine the fit calls them a
    // limit and on another transient `errors` (Windows CI). Either way a finding reports
    // them, and its next step is the run below.
    let thr = findings
        .iter()
        .find(|f| {
            ["throttling", "rate_limit", "key_limit", "errors"]
                .contains(&f["code"].as_str().unwrap())
        })
        .unwrap_or_else(|| panic!("a finding for the 503s: {findings:#?}"));
    // The workload on an operator the user names, never the traced bucket or its endpoint
    // (18.2 named both, and a pasted command wrote its load to production).
    let run_cmd = "oprobe run OPERATOR -c ";
    assert!(
        thr["remedy"]["next"].as_str().unwrap().starts_with(run_cmd),
        "{thr:#}"
    );
    for f in findings {
        let code = f["code"].as_str().unwrap();
        assert!(
            oprobe::model::trace_file::TRACE_FINDINGS.contains(&code)
                || oprobe::model::trace_file::OP_TRACE_FINDINGS.contains(&code),
            "{code} needs a varied load"
        );
    }

    // Text: the workload reads "production trace".
    let o = oprobe(dir.path(), &["show", f]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("production trace"), "{text}");
    assert!(!text.contains("small-files"), "{text}");
    assert!(text.contains("OPERATOR: a test bucket"), "{text}");
    for said in [&text, &v.to_string().into()] {
        assert!(!said.contains("oprobe run s3://"), "{said}");
    }
    // The first step after a trace, for a person and for an agent.
    let next = &v["next"][0];
    assert!(next["cli"].as_str().unwrap().starts_with(run_cmd), "{next}");
    assert!(
        next["title"].as_str().unwrap().contains("a test bucket"),
        "{next}"
    );

    // Prove needs a run oprobe drove.
    let o = oprobe(dir.path(), &["prove", f, "-o", "json"]);
    assert_eq!(
        o.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
    let e = json(&o);
    validate("error", &e);
    assert_eq!(e["error"]["code"], "usage.invalid_argument");
    assert!(
        e["error"]["hint"]
            .as_str()
            .unwrap()
            .contains(&format!("`{run_cmd}")),
        "{e:#}"
    );
    let o = oprobe(dir.path(), &["prove", f]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains(run_cmd));

    // Nothing was stored: a trace is opened, not imported.
    assert!(!dir.path().join("data").join("runs").exists());
}

/// Older and later major trace formats are refused cleanly with `usage.invalid_argument` and a
/// hint (11.0 reads `oprobe.trace/11` and `/10`).
#[tokio::test(flavor = "multi_thread")]
async fn other_trace_majors_are_refused_with_a_hint() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("own.oprobe");
    traced_workload(
        &own,
        LabConfig::default(),
        oprobe::trace::Config::default(),
        1,
    )
    .await;
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&own).unwrap()).unwrap();
    for fmt in [
        "oprobe.trace/6",
        "oprobe.trace/7",
        "oprobe.trace/8",
        "oprobe.trace/9",
        "oprobe.trace/12",
    ] {
        let mut d = doc.clone();
        d["format"] = fmt.into();
        let file = dir.path().join("other.oprobe");
        std::fs::write(&file, serde_json::to_vec(&d).unwrap()).unwrap();
        let o = oprobe(dir.path(), &["show", file.to_str().unwrap(), "-o", "json"]);
        assert_eq!(o.status.code(), Some(2), "{fmt}");
        let e = json(&o);
        validate("error", &e);
        assert_eq!(e["error"]["code"], "usage.invalid_argument", "{fmt}: {e}");
        assert!(e["error"]["hint"].is_string(), "{fmt}: {e}");
    }
}

/// A trace written by oprobe-trace 10.1 (`tests/fixtures/trace-10.1.oprobe`, checked in: 30
/// writes, 30 reads, 10 stats and 3 stats of missing keys on a lab with a 2 ms latency and a
/// 60 ms straggler every 20th request) opens in this version: 11.0 reads `oprobe.trace/10`
/// (design v11 D7), and a later format change must keep reading it.
#[test]
fn a_10_1_trace_file_still_opens() {
    let dir = tempfile::tempdir().unwrap();
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/trace-10.1.oprobe");
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(doc["format"], "oprobe.trace/10");
    assert_eq!(doc["oprobe_trace_version"], "10.1.0");
    let o = oprobe(dir.path(), &["show", file.to_str().unwrap(), "-o", "json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v = json(&o);
    let r = &v["report"];
    validate("report", r);
    assert_eq!(r["run"]["source"], "trace");
    assert_eq!(r["spec"]["operator_ref"], "s3://app-bucket/prod");
    assert_eq!(r["summary"]["ops_count"].as_u64().unwrap(), 73);
    // Its three `stat`s of missing keys were answered (18.3; 10.1 called them failed).
    assert_eq!(r["summary"]["failed_ops_count"].as_u64().unwrap(), 0);
    let verbs: Vec<&str> = r["verbs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["verb"].as_str().unwrap())
        .collect();
    for v in ["read.full", "write", "stat"] {
        assert!(verbs.contains(&v), "{v}: {verbs:?}");
    }
    // The rows came along: the slowest operations have their requests.
    assert!(
        r["connections"]["requests_count"].as_u64().unwrap() >= 73,
        "{}",
        r["connections"]
    );
    // The text view opens it too, and names what wrote it: oprobe-trace has its own version
    // line from 1.0, so "oprobe 1.0.0" would name a version oprobe never had.
    let o = oprobe(dir.path(), &["show", file.to_str().unwrap()]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let text = String::from_utf8_lossy(&o.stdout);
    let head = text.lines().next().unwrap();
    assert!(head.starts_with("oprobe-trace 10.1.0 "), "{head}");
}

/// One 404 in a production trace (an application reading a key that is not there) is not
/// an `errors` finding: a trace's failures meet the same minimum share as a run's (K14). Many
/// of them are.
#[tokio::test(flavor = "multi_thread")]
async fn one_missing_key_in_a_trace_is_not_an_errors_finding() {
    let dir = tempfile::tempdir().unwrap();
    let codes = |file: &Path| -> Vec<String> {
        let o = oprobe(dir.path(), &["show", file.to_str().unwrap(), "-o", "json"]);
        assert_eq!(
            o.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&o.stderr)
        );
        json(&o)["report"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["code"].as_str().unwrap().to_owned())
            .collect()
    };
    let one = dir.path().join("one-404.oprobe");
    traced_workload_with(
        &one,
        LabConfig::default(),
        oprobe::trace::Config::default(),
        2,
        1,
    )
    .await;
    let c = codes(&one);
    assert!(!c.iter().any(|x| x == "errors"), "{c:?}");
    let many = dir.path().join("many-404.oprobe");
    traced_workload_with(
        &many,
        LabConfig::default(),
        oprobe::trace::Config::default(),
        2,
        20,
    )
    .await;
    let c = codes(&many);
    assert!(c.iter().any(|x| x == "errors"), "{c:?}");
}

/// Stragglers and connections dialled for every request show in a trace's findings too:
/// they read the request rows, not operations.
#[tokio::test(flavor = "multi_thread")]
async fn a_trace_shows_stragglers_and_cold_connections() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("stragglers.trace");
    let faults = LabConfig {
        straggler_every_n: 25,
        straggler_delay: Duration::from_millis(250),
        ..Default::default()
    };
    let cfg = oprobe::trace::Config::default().keep_alive(false);
    traced_workload(&file, faults, cfg, 5).await;
    let o = oprobe(dir.path(), &["show", file.to_str().unwrap(), "-o", "json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let r = &json(&o)["report"];
    validate("report", r);
    assert_eq!(r["run"]["source"], "trace");
    let codes: Vec<&str> = r["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"tail_stragglers"), "{codes:?}");
    assert!(codes.contains(&"cold_connections"), "{codes:?}");
    assert!(!codes.contains(&"throttling"), "{codes:?}");
}

/// A hostile or corrupt trace file never panics `show FILE`: values out of range (a huge,
/// negative or absurd elapsed time, counters at `u64::MAX`, latencies that overflow) are refused
/// as `usage.invalid_argument` with a hint, or read with saturating arithmetic.
#[tokio::test(flavor = "multi_thread")]
async fn hostile_trace_values_never_panic_show() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("good.oprobe");
    traced_workload(
        &good,
        LabConfig::default(),
        oprobe::trace::Config::default(),
        1,
    )
    .await;
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&good).unwrap()).unwrap();
    let max = Value::from(u64::MAX);
    type Mutation = (&'static str, bool, Box<dyn Fn(&mut Value)>);
    let set_reqs = |field: &'static str, v: Value| -> Box<dyn Fn(&mut Value)> {
        Box::new(move |d: &mut Value| {
            for r in d["rows"]["reqs"].as_array_mut().unwrap() {
                r[field] = v.clone();
            }
        })
    };
    let set_apis = |field: &'static str, v: Value| -> Box<dyn Fn(&mut Value)> {
        Box::new(move |d: &mut Value| {
            for a in d["snapshot"]["apis"].as_array_mut().unwrap() {
                a[field] = v.clone();
            }
        })
    };
    // (what, must be refused, mutation)
    let cases: Vec<Mutation> = vec![
        (
            "huge elapsed",
            true,
            Box::new(|d| d["snapshot"]["elapsed_s"] = Value::from(1e300)),
        ),
        (
            "negative elapsed",
            true,
            Box::new(|d| d["snapshot"]["elapsed_s"] = Value::from(-5.0)),
        ),
        (
            "elapsed past u64 seconds",
            true,
            Box::new(|d| d["snapshot"]["elapsed_s"] = Value::from(1.9e19)),
        ),
        (
            "absurd latency",
            true,
            Box::new(|d| d["snapshot"]["summary"]["latency"]["p99_ms"] = Value::from(1e300)),
        ),
        (
            "negative latency",
            true,
            Box::new(|d| d["snapshot"]["apis"][0]["stages"]["total"]["p50_ms"] = Value::from(-3.0)),
        ),
        (
            "api counts at u64::MAX",
            false,
            set_apis("count", max.clone()),
        ),
        ("api bytes at u64::MAX", false, {
            let up = set_apis("bytes_up", max.clone());
            let down = set_apis("bytes_down", max.clone());
            Box::new(move |d| {
                up(d);
                down(d);
            })
        }),
        ("request bytes at u64::MAX", false, {
            let up = set_reqs("bytes_up", max.clone());
            let down = set_reqs("bytes_down", max.clone());
            Box::new(move |d| {
                up(d);
                down(d);
            })
        }),
        ("request times at u64::MAX", false, {
            let t = set_reqs("t_us", max.clone());
            let total = set_reqs("total_us", max.clone());
            Box::new(move |d| {
                t(d);
                total(d);
            })
        }),
        (
            "garbage created_at",
            false,
            Box::new(|d| d["created_at"] = Value::from("9999-99-99T99:99:99Z")),
        ),
    ];
    for (what, refused, mutate) in cases {
        let mut d = doc.clone();
        mutate(&mut d);
        let file = dir.path().join("hostile.oprobe");
        std::fs::write(&file, serde_json::to_vec(&d).unwrap()).unwrap();
        let o = oprobe(dir.path(), &["show", file.to_str().unwrap(), "-o", "json"]);
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(
            !stderr.contains("panicked"),
            "{what}: show panicked: {stderr}"
        );
        match o.status.code() {
            Some(0) if !refused => {
                json(&o);
            }
            Some(2) => {
                let e = json(&o);
                assert_eq!(e["error"]["code"], "usage.invalid_argument", "{what}: {e}");
                assert!(e["error"]["hint"].is_string(), "{what}: {e}");
            }
            other => panic!("{what}: exit {other:?}\n{stderr}"),
        }
        if refused {
            assert_eq!(o.status.code(), Some(2), "{what}: {stderr}");
        }
    }
}

/// An embedded layer has no sampler: the timeline's new connections and peak requests in
/// flight are filled where a connection is dialed and a request starts (9.0 showed 0 and 0).
#[tokio::test(flavor = "multi_thread")]
async fn an_embedded_trace_fills_connections_and_inflight_per_interval() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("conns.oprobe");
    // No keep-alive: every request dials.
    let cfg = oprobe::trace::Config::default().keep_alive(false);
    traced_workload(&file, LabConfig::default(), cfg, 2).await;
    let o = oprobe(dir.path(), &["show", file.to_str().unwrap(), "-o", "json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let r = &json(&o)["report"];
    let tl = r["timeline"].as_array().unwrap();
    assert!(!tl.is_empty());
    let dialed: u64 = tl
        .iter()
        .map(|p| p["new_connections_count"].as_u64().unwrap_or(0))
        .sum();
    let peak = tl
        .iter()
        .map(|p| p["inflight_peak_count"].as_u64().unwrap_or(0))
        .max()
        .unwrap();
    assert_eq!(
        dialed,
        r["connections"]["dialed_count"].as_u64().unwrap(),
        "{tl:#?}"
    );
    assert!(dialed > 0, "{tl:#?}");
    assert!(peak >= 1, "{tl:#?}");
}

/// A trace saved as aggregates only (`Snapshot::save`) keeps no rows but the slowest
/// operations rebuilt from its aggregates: a range or a grouping of those would describe a
/// handful of slow operations, not the traffic, so both are refused (9.0 printed them).
#[tokio::test(flavor = "multi_thread")]
async fn an_aggregates_only_trace_refuses_ranges_and_groupings() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("aggregates.oprobe");
    let faults = LabConfig {
        straggler_every_n: 10,
        straggler_delay: Duration::from_millis(30),
        ..Default::default()
    };
    traced_workload_saved(&file, faults, oprobe::trace::Config::default(), 3, 0, false).await;
    let f = file.to_str().unwrap();
    let o = oprobe(dir.path(), &["show", f, "-o", "json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    validate("report", &json(&o)["report"]);
    for extra in [
        &["--by", "api"][..],
        &["--since", "0s"][..],
        &["--by", "stage"][..],
    ] {
        let mut args = vec!["show", f];
        args.extend_from_slice(extra);
        args.extend(["-o", "json"]);
        let o = oprobe(dir.path(), &args);
        assert_eq!(
            o.status.code(),
            Some(2),
            "{extra:?}: {}",
            String::from_utf8_lossy(&o.stdout)
        );
        let e = &json(&o)["error"];
        assert_eq!(e["code"], "usage.invalid_argument", "{e}");
        assert!(
            e["hint"].as_str().unwrap().contains("aggregates only"),
            "{e}"
        );
    }
    // The same trace saved with its rows takes both.
    let file = dir.path().join("rows.oprobe");
    traced_workload_saved(
        &file,
        LabConfig::default(),
        oprobe::trace::Config::default(),
        1,
        0,
        true,
    )
    .await;
    let o = oprobe(
        dir.path(),
        &["show", file.to_str().unwrap(), "--by", "api", "-o", "json"],
    );
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// A trace of an operator that kept its own HTTP client (`Config::keep_http_transport`): its
/// connections were not observed, and the profile says so instead of counting them (9.2
/// printed "0 dialed in the window · 100.0% of requests warm" and described the instrumented
/// client the application did not use).
#[tokio::test(flavor = "multi_thread")]
async fn a_trace_of_the_operators_own_client_says_its_connections_were_not_observed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("kept.oprobe");
    let lab = LabServer::spawn("127.0.0.1:0", LabConfig::default())
        .await
        .expect("lab starts");
    let opts = [
        ("bucket", "app-bucket"),
        ("region", "us-east-1"),
        ("endpoint", lab.endpoint_url.as_str()),
        ("access_key_id", "oprobe-lab"),
        ("secret_access_key", "oprobe-lab-secret"),
        ("disable_config_load", "true"),
    ];
    // The application's own client: OpenDAL's reqwest transport, built by the application.
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let own = opendal_http_transport_reqwest::ReqwestTransport::new(client);
    let context =
        opendal::OperationContext::new().with_http_transport(opendal::HttpTransporter::new(own));
    let cfg = oprobe::trace::Config::default().keep_http_transport(true);
    let (layer, handle) = oprobe::trace::layer(cfg);
    opendal::install_default();
    let op = opendal::Operator::via_iter("s3", opts.map(|(k, v)| (k.to_owned(), v.to_owned())))
        .unwrap()
        .with_context(context)
        .layer(layer);
    for i in 0..40 {
        op.write(&format!("logs/k{i}"), vec![7u8; 4096])
            .await
            .unwrap();
        assert_eq!(op.read(&format!("logs/k{i}")).await.unwrap().len(), 4096);
        op.stat(&format!("logs/k{i}")).await.unwrap();
    }
    handle.save(&file).unwrap();
    let served = lab.requests_served();
    assert!(served >= 100, "{served} requests reached the lab");

    let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let service = &saved["service"];
    assert_eq!(service["http_transport"], "installed", "{service}");
    assert!(service.get("http_version").is_none(), "{service}");

    let shown = oprobe(dir.path(), &["show", file.to_str().unwrap(), "--detail"]);
    let text = String::from_utf8_lossy(&shown.stdout);
    assert_eq!(shown.status.code(), Some(0), "{text}");
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        words.contains("dials not observed · reuse not observed"),
        "{text}"
    );
    assert!(words.contains("conn not observed"), "{text}");
    for wrong in ["requests warm", "dialed in the window", "conn#0"] {
        assert!(!words.contains(wrong), "{wrong}\n{text}");
    }

    let o = oprobe(dir.path(), &["show", file.to_str().unwrap(), "-o", "json"]);
    let doc = json(&o);
    validate("report", &doc["report"]);
    let c = &doc["report"]["connections"];
    assert_eq!(c["reused_requests_count"], 0, "{c}");
    assert_eq!(c["dialed_count"], 0, "{c}");
    assert!(c["http1_requests_count"].as_u64().unwrap() >= 100, "{c}");
    // No finding reads what was not observed.
    let findings = doc["report"]["findings"].as_array().unwrap();
    assert!(
        findings.iter().all(|f| f["code"] != "cold_connections"),
        "{findings:#?}"
    );
}

/// 13.0: an application whose runtime stood still says so in its trace, and the profile warns that
/// its latencies are the client's.
#[tokio::test]
async fn a_trace_says_when_its_application_stood_still() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("prod.oprobe");
    let lab = LabServer::spawn("127.0.0.1:0", LabConfig::default())
        .await
        .unwrap();
    let opts = [
        ("bucket", "app-bucket"),
        ("region", "us-east-1"),
        ("endpoint", lab.endpoint_url.as_str()),
        ("access_key_id", "oprobe-lab"),
        ("secret_access_key", "oprobe-lab-secret"),
        ("disable_config_load", "true"),
    ];
    let (layer, handle) = oprobe::trace::layer(oprobe::trace::Config::default().proxy(None));
    opendal::install_default();
    let op = opendal::Operator::via_iter("s3", opts.map(|(k, v)| (k.to_owned(), v.to_owned())))
        .unwrap()
        .layer(layer);
    op.write("k", vec![7u8; 4096]).await.unwrap();
    std::thread::sleep(Duration::from_millis(600));
    op.read("k").await.unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    handle.save(&file).unwrap();
    let o = oprobe(
        dir.path(),
        &["show", file.to_str().unwrap(), "--detail", "-o", "json"],
    );
    let v = json(&o);
    validate("show", &v);
    let ms = v["report"]["self"]["client_stalled_ms"].as_f64().unwrap();
    assert!(ms >= 550.0, "{}", v["report"]["self"]);
    assert!(
        v["report"]["warnings"].to_string().contains("stood still"),
        "{}",
        v["report"]["warnings"]
    );
}

/// 13.0: the application's own names for its work. `show --by label` splits the operations and
/// their requests by them, and a file whose operations carry none is refused with what to add.
#[tokio::test(flavor = "multi_thread")]
async fn an_application_labels_its_work() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("prod.oprobe");
    let lab = LabServer::spawn("127.0.0.1:0", LabConfig::default())
        .await
        .unwrap();
    let opts = [
        ("bucket", "app-bucket"),
        ("region", "us-east-1"),
        ("endpoint", lab.endpoint_url.as_str()),
        ("access_key_id", "oprobe-lab"),
        ("secret_access_key", "oprobe-lab-secret"),
        ("disable_config_load", "true"),
    ];
    let (layer, handle) = oprobe::trace::layer(oprobe::trace::Config::default().proxy(None));
    opendal::install_default();
    let op = opendal::Operator::via_iter("s3", opts.map(|(k, v)| (k.to_owned(), v.to_owned())))
        .unwrap()
        .layer(layer);
    op.write("k", vec![7u8; 4096]).await.unwrap();
    let plain = dir.path().join("plain.oprobe");
    handle.save(&plain).unwrap();
    let read = |n: usize| {
        let op = op.clone();
        async move {
            for _ in 0..n {
                op.read("k").await.unwrap();
            }
        }
    };
    oprobe::trace::label("query", read(5)).await;
    oprobe::trace::label("compaction", read(3)).await;
    handle.save(&file).unwrap();

    let f = file.to_str().unwrap();
    let o = oprobe(dir.path(), &["show", f, "--by", "label", "-o", "json"]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    let v = json(&o);
    validate("show", &v);
    let text = String::from_utf8(oprobe(dir.path(), &["show", f, "--by", "label"]).stdout).unwrap();
    for (name, n) in [("query", 5), ("compaction", 3), ("(no label)", 1)] {
        assert!(text.contains(name), "{text}");
        let row = v["by"]["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["key"] == name)
            .unwrap_or_else(|| panic!("no {name}: {:#}", v["by"]));
        assert_eq!(row["requests_count"], n, "{row:#}");
    }
    let o = oprobe(
        dir.path(),
        &["show", plain.to_str().unwrap(), "--by", "label"],
    );
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("oprobe_trace::label("), "{err}");
}
