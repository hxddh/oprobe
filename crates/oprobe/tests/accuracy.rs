//! How often is a conclusion right? Each case runs a workload whose cause of slowness is known,
//! because the test made it, and counts what the run said:
//!
//! - **right**: the cause's finding, at high or medium confidence;
//! - **unsure**: the cause's finding at low confidence (the run says it cannot tell);
//! - **missed**: no such finding;
//! - **wrong**: another finding at *high* confidence that the case's cause does not produce.
//!
//! The gate is on the last one: at most 5 % of the high-confidence findings may be wrong. A
//! miss is a cost; a sure and wrong answer is what makes a profiler useless.
//!
//! - `lab_causes`: the lab's faults, on a quiet client, on one whose CPUs are all busy, and (Unix)
//!   on one that stops now and then: what a laptop, a VM or a shared runner does to a process, and
//!   what made 13.0 to 15.0 sure of stragglers that were its own pause.
//! - `lab_causes_in_an_engines_traffic`: the lab's faults met by what a query engine does (bursts
//!   of footers, then of column chunks from tens of kilobytes to megabytes, query after query),
//!   recorded and replayed. The even load of a preset hides what such traffic shows: until 18.0
//!   replays of DataFusion's queries read a bandwidth cap no service had.
//! - `real_service_causes`: causes the client makes (no keep-alive, small list pages, ranges not
//!   coalesced), on the operator `OPROBE_ACCURACY_TARGET` names (a URL, or an `op.toml` with
//!   `${ENV}` credentials). Without the variable it has no service to measure and returns with
//!   a note. CI points it at MinIO.
//! - `OPROBE_ACCURACY_ROUNDS` repeats each case (default 1). The published numbers and how to
//!   measure your own service: `docs/accuracy.md`.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oprobe::report::evidence::Query;
use serde_json::Value;

/// One lab or one target at a time, also under `cargo test`: two measure each other.
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Case {
    name: &'static str,
    args: Vec<&'static str>,
    /// The finding the cause must raise (`None`: nothing is wrong).
    cause: Option<&'static str>,
    /// Findings that are true of the case as well.
    also: &'static [&'static str],
}

fn lab(
    name: &'static str,
    cause: impl Into<Option<&'static str>>,
    also: &'static [&'static str],
) -> Case {
    Case {
        name,
        args: vec![name],
        cause: cause.into(),
        also,
    }
}

/// The machine the workload runs on.
#[derive(Clone, Copy, PartialEq)]
enum Client {
    Quiet,
    /// Every CPU is taken ([`Busy`]): the client is a bound as well.
    Busy,
    /// The process stops for up to 0.4 s, again and again.
    #[cfg(unix)]
    Paused,
}

#[derive(Default)]
struct Tally {
    right: u32,
    unsure: u32,
    missed: u32,
    sure: u32,
    wrong: Vec<String>,
}

fn run(dir: &Path, args: &[&str], client: Client) -> Value {
    // A replay names the lab by its endpoint, which has credentials of its own.
    let replay = args.contains(&"--replay");
    let (out, err) = (dir.join("stdout"), dir.join("stderr"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_oprobe"))
        .env("OPROBE_DATA_DIR", dir.join("data"))
        .env("OPROBE_CONFIG", dir.join("config.toml"))
        .env_remove("OPROBE_OUTPUT")
        .envs(replay.then_some(("AWS_ACCESS_KEY_ID", "oprobe-lab")))
        .envs(replay.then_some(("AWS_SECRET_ACCESS_KEY", "oprobe-lab-secret")))
        .args(["--color", "never", "-q", "run"])
        .args(args)
        .args(["--detail", "-o", "json"])
        .stdout(std::fs::File::create(&out).unwrap())
        .stderr(std::fs::File::create(&err).unwrap())
        .spawn()
        .unwrap();
    match client {
        #[cfg(unix)]
        Client::Paused => pause(&mut child),
        _ => {}
    }
    child.wait().unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap_or_default();
    let r = v["runs"][0]["report"].clone();
    assert!(
        r["findings"].is_array(),
        "oprobe run {args:?} gave no report: {}",
        std::fs::read_to_string(&err).unwrap_or_default()
    );
    rows_show_every_finding(dir, &r);
    r
}

/// "Show all in a table" on a finding is never an empty table.
fn rows_show_every_finding(dir: &Path, report: &Value) {
    let id = report["run"]["id"].as_str().unwrap();
    let file = dir.join(format!("data/runs/{id}.oprobe"));
    let run = oprobe::store::read_run_file(&file).unwrap();
    for f in &run.report.findings {
        if let Some(q) = Query::of_finding(&run, &f.code, &f.evidence.op_ids) {
            assert!(!q.find(&run).is_empty(), "no rows for {}: {q:?}", f.code);
        }
    }
}

/// Stops the process and lets it go on until it ends: pauses of 60, 400 and 150 ms, between
/// them long enough to measure something. Its warm-up is left alone.
#[cfg(unix)]
fn pause(child: &mut std::process::Child) {
    use std::time::Duration;
    let id = child.id().to_string();
    let signal = |s: &str| {
        let done = Command::new("kill").args([s, &id]).status().unwrap();
        assert!(done.success(), "kill {s}");
    };
    std::thread::sleep(Duration::from_millis(900));
    for (stopped, running) in [(60, 350), (400, 500), (150, 300)].iter().cycle() {
        // Until it is waited for, an ended child keeps its id: no other process is stopped.
        if child.try_wait().unwrap().is_some() {
            return;
        }
        signal("-STOP");
        std::thread::sleep(Duration::from_millis(*stopped));
        signal("-CONT");
        std::thread::sleep(Duration::from_millis(*running));
    }
}

fn judge(case: &Case, report: &Value, client: Client, t: &mut Tally) {
    let findings = report["findings"].as_array().unwrap();
    let confidence = |code: &str| {
        findings
            .iter()
            .find(|f| f["code"] == code)
            .map(|f| f["confidence"].as_str().unwrap_or_default().to_owned())
    };
    match case.cause.map(confidence) {
        Some(Some(c)) if c == "low" => t.unsure += 1,
        Some(None) => t.missed += 1,
        Some(Some(_)) => t.right += 1,
        None => {}
    }
    for f in findings.iter().filter(|f| f["confidence"] == "high") {
        t.sure += 1;
        let code = f["code"].as_str().unwrap();
        // A client whose CPUs the test keeps busy, or that it stops, is client bound.
        let known = Some(code) == case.cause
            || case.also.contains(&code)
            || (client != Client::Quiet && code == "client_bound");
        if !known {
            t.wrong
                .push(format!("{}: {code}: {}", case.name, f["cause"]));
        }
    }
}

/// Runs every case, prints the table (`--nocapture`) and holds the gate.
fn measure(title: &str, cases: &[Case], shared: &[&str], client: Client) {
    let rounds: u32 = std::env::var("OPROBE_ACCURACY_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let dir = tempfile::tempdir().unwrap();
    let mut table = format!(
        "\n### {title}, {rounds} run(s) each\n\n| Case | Cause | Right | Unsure | Missed | Sure findings | Of them wrong |\n|---|---|---|---|---|---|---|\n"
    );
    let (mut sure, mut wrong) = (0, Vec::new());
    for case in cases {
        let mut t = Tally::default();
        let mut args = case.args.clone();
        args.extend_from_slice(shared);
        for _ in 0..rounds {
            judge(case, &run(dir.path(), &args, client), client, &mut t);
        }
        let of = |n: u32| match case.cause {
            Some(_) => n.to_string(),
            None => "–".to_owned(),
        };
        table += &format!(
            "| {} | {} | {} | {} | {} | {} | {} |\n",
            case.name,
            case.cause.map_or("none".to_owned(), |c| format!("`{c}`")),
            of(t.right),
            of(t.unsure),
            of(t.missed),
            t.sure,
            t.wrong.len(),
        );
        sure += t.sure;
        wrong.append(&mut t.wrong);
    }
    println!(
        "{table}\n{} of {sure} high-confidence findings wrong\n",
        wrong.len()
    );
    assert!(
        wrong.len() as f64 <= 0.05 * f64::from(sure),
        "{} of {sure} high-confidence findings are wrong: {wrong:#?}",
        wrong.len()
    );
}

/// Every CPU kept busy until it is dropped.
struct Busy(Arc<AtomicBool>);

impl Busy {
    fn new() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        for _ in 0..std::thread::available_parallelism().map_or(2, usize::from) {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
        }
        Self(stop)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The lab's faults (`docs/cli.md`, `oprobe lab`), each on the workload that shows it.
fn lab_cases() -> Vec<Case> {
    vec![
        // Nothing is wrong only while the client has room: the lab answers in about a
        // millisecond from the same process, and at the default 16 workers the two take 83 % of
        // 4 cores, beside the 85 % at which the client is the bound (a Windows runner passed it,
        // and the run said so). Two workers take 45 %.
        Case {
            args: vec!["lab://clean", "-c", "2"],
            ..lab("lab://clean -c 2", None, &["repeated_reads"])
        },
        lab("lab://throttle", "throttling", &["repeated_reads"]),
        lab("lab://ratelimit", "rate_limit", &["repeated_reads"]),
        lab("lab://timevarying", "rate_limit", &["repeated_reads"]),
        lab("lab://hotkey", "key_limit", &["repeated_reads"]),
        lab("lab://bandwidth", "bandwidth_cap", &["repeated_reads"]),
        lab("lab://stragglers", "tail_stragglers", &["repeated_reads"]),
        lab("lab://hang", "hung_requests", &["repeated_reads"]),
        lab("lab://flaky", "errors", &["repeated_reads"]),
        // Half of its random failures are 503s: throttled answers that follow no limit.
        lab("lab://noisy", "errors", &["repeated_reads", "throttling"]),
        lab("lab://uplink", "slow_multipart", &[]),
        lab("lab://dial", "cold_connections", &["repeated_reads"]),
        lab("lab://churn", "cold_connections", &["repeated_reads"]),
        // Four column chunks beside each other, and a HEAD before every scan.
        lab(
            "lab://parquet",
            "small_ranges",
            &["metadata_cost", "throttling", "repeated_reads"],
        ),
        Case {
            args: vec!["lab://parquet", "-c", "48"],
            ..lab(
                "lab://parquet -c 48",
                "throttling",
                &["metadata_cost", "small_ranges", "repeated_reads"],
            )
        },
        lab("lab://listing", "metadata_cost", &[]),
    ]
}

#[test]
fn lab_causes() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    measure(
        "Lab, quiet client",
        &lab_cases(),
        &["-d", "2s"],
        Client::Quiet,
    );
}

/// The same faults seen by a client that gets a fraction of its CPUs and reads every response
/// late: what a shared runner does, and what issue #68 was. Fewer findings are expected to be
/// right; none may be wrong and sure.
#[test]
fn lab_causes_on_a_busy_client() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let _busy = Busy::new();
    measure(
        "Lab, busy client",
        &lab_cases(),
        &["-d", "2s"],
        Client::Busy,
    );
}

/// The same faults seen by a client that stops for up to 0.4 s at a time (a laptop's sleep, a VM
/// moved, a runner without a CPU to give): requests in flight then look slow, and are not.
#[cfg(unix)]
#[test]
fn lab_causes_on_a_paused_client() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    measure(
        "Lab, paused client",
        &lab_cases(),
        &["-d", "2s"],
        Client::Paused,
    );
}

/// A query engine for `queries` turns on `lab`: a listing, every file's footer at once, then the
/// column chunks of the files, 16 at a time. Leaves what it did in `file`.
async fn engine(lab: &str, file: &Path, queries: usize) {
    use futures::{StreamExt, TryStreamExt};
    let opts = [
        ("bucket", "app-bucket"),
        ("region", "us-east-1"),
        ("endpoint", lab),
        ("access_key_id", "oprobe-lab"),
        ("secret_access_key", "oprobe-lab-secret"),
        ("disable_config_load", "true"),
    ];
    let cfg = oprobe::trace::Config::default()
        .proxy(None)
        .record_workload(100_000);
    let (layer, handle) = oprobe::trace::layer(cfg);
    let retries = handle.retry_notify();
    opendal::install_default();
    let op = opendal::Operator::via_iter("s3", opts.map(|(k, v)| (k.to_owned(), v.to_owned())))
        .unwrap()
        .layer(layer)
        .layer(opendal::layers::RetryLayer::new().with_notify(retries));
    const FILES: usize = 12;
    const SIZE: u64 = 4 << 20;
    for i in 0..FILES {
        let body = vec![i as u8; SIZE as usize];
        op.write(&format!("t/{i}"), body).await.unwrap();
    }
    handle.save_and_reset(file.with_extension("setup")).unwrap();
    for q in 0..queries {
        oprobe::trace::label("query", async {
            assert_eq!(op.list("t/").await?.len(), FILES);
            let read = |(i, from, len): (usize, u64, u64)| {
                let op = op.clone();
                async move {
                    op.read_with(&format!("t/{i}"))
                        .range(from..from + len)
                        .await
                }
            };
            let footers = (0..FILES).map(|i| (i, SIZE - (64 << 10), 64 << 10));
            let _: Vec<_> = futures::stream::iter(footers.map(read))
                .buffer_unordered(16)
                .try_collect()
                .await?;
            // One query reads a narrow column of every file, the next one a wide one.
            let len = [40 << 10, 300 << 10, 1500 << 10][q % 3];
            let chunks = (0..FILES * 2).map(|k| (k % FILES, (k / FILES) as u64 * (2 << 20), len));
            let _: Vec<_> = futures::stream::iter(chunks.map(read))
                .buffer_unordered(16)
                .try_collect()
                .await?;
            Ok::<(), opendal::Error>(())
        })
        .await
        .unwrap();
    }
    handle.save(file).unwrap();
}

#[test]
fn lab_causes_in_an_engines_traffic() {
    use oprobe::lab::Scenario;
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    // It serves the labs until the replays are done.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cases = Vec::new();
    let mut labs = Vec::new();
    // `serial_reads` is true of all: a query reads nothing before it has the footers.
    const ALSO: &[&str] = &["repeated_reads", "serial_reads"];
    for (name, scenario, cause, queries) in [
        ("clean", Scenario::Clean, None, 60),
        ("throttle", Scenario::Throttle, Some("throttling"), 12),
        ("bandwidth", Scenario::Bandwidth, Some("bandwidth_cap"), 12),
        (
            "stragglers",
            Scenario::Stragglers,
            Some("tail_stragglers"),
            20,
        ),
        ("flaky", Scenario::Flaky, Some("errors"), 20),
        ("dial", Scenario::Dial, None, 30),
    ] {
        let file = dir.path().join(format!("{name}.oprobe"));
        let server = rt.block_on(async {
            let server = oprobe::lab::LabServer::spawn("127.0.0.1:0", scenario.config())
                .await
                .unwrap();
            engine(&server.endpoint_url, &file, queries).await;
            server
        });
        let endpoint = format!("options.endpoint={}", server.endpoint_url);
        let args: [&'static str; 7] = [
            "s3://test-bucket/x",
            "--replay",
            file.to_str().unwrap().to_owned().leak(),
            "--set",
            endpoint.leak(),
            "--set",
            "options.region=us-east-1",
        ];
        cases.push(Case {
            args: args.to_vec(),
            ..lab(name, cause, ALSO)
        });
        labs.push(server);
    }
    measure("Lab, an engine's traffic", &cases, &[], Client::Quiet);
}

#[test]
fn real_service_causes() {
    let Ok(target) = std::env::var("OPROBE_ACCURACY_TARGET") else {
        eprintln!("OPROBE_ACCURACY_TARGET not set: no service to measure (CI provides MinIO)");
        return;
    };
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let target: &'static str = target.leak();
    // What a service may do on its own, whatever the client does.
    const SERVICE: &[&str] = &[
        "tail_stragglers",
        "bandwidth_cap",
        "client_bound",
        "repeated_reads",
    ];
    let case = |name, cause, args: &[&'static str], also| Case {
        name,
        args: [&[target], args].concat(),
        cause,
        also,
    };
    const SCAN: &str = r#"mix=[{"op":"parquet_scan","weight":1,"columns":16,"column_size":"16KiB","footer_size":"16KiB"}]"#;
    let cases = [
        case("a small, plain load", None, &["-c", "4"], SERVICE),
        case(
            "keep-alive off",
            Some("cold_connections"),
            &["-c", "4", "--set", "http.keep_alive=false"],
            SERVICE,
        ),
        case(
            "lists of 16 keys a page",
            Some("metadata_cost"),
            &["--preset", "list-stat", "-c", "4", "--set", "list.limit=16"],
            SERVICE,
        ),
        case(
            "column chunks 2 MiB apart, one by one",
            Some("small_ranges"),
            &[
                "--set",
                SCAN,
                "--objects",
                "4",
                "--object-size",
                "32MiB",
                "-c",
                "4",
            ],
            &[
                "metadata_cost",
                "tail_stragglers",
                "bandwidth_cap",
                "client_bound",
                "repeated_reads",
            ],
        ),
    ];
    let title = format!(
        "{} (client-made causes)",
        target.split("://").next().unwrap()
    );
    measure(&title, &cases, &["-d", "10s"], Client::Quiet);
}

/// `oprobe run ARGS` in `dir`, then the run's `insight` as `show` gives it, with the report.
fn insight(dir: &Path, args: &[&str]) -> (Value, Value) {
    let r = run(dir, args, Client::Quiet);
    let o = Command::new(env!("CARGO_BIN_EXE_oprobe"))
        .env("OPROBE_DATA_DIR", dir.join("data"))
        .env("OPROBE_CONFIG", dir.join("config.toml"))
        .env_remove("OPROBE_OUTPUT")
        .args(["show", r["run"]["id"].as_str().unwrap(), "-o", "json"])
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let i = v["insight"].clone();
    assert!(i.is_object(), "{args:?}: no insight");
    // Whatever the run: a band's stages are the whole of its mean operation.
    for b in i["bands"].as_array().unwrap() {
        let sum: f64 = b["stages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["mean_ms"].as_f64().unwrap())
            .sum();
        let mean = b["mean_ms"].as_f64().unwrap();
        assert!((sum - mean).abs() <= mean * 1e-6 + 1e-6, "{args:?}: {b:#}");
    }
    (i, r)
}

/// The share of `stage` in the mean operation of the band from `quantile` on.
fn share(i: &Value, quantile: f64, stage: &str) -> f64 {
    let b = i["bands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["from_quantile"].as_f64() == Some(quantile))
        .unwrap_or_else(|| panic!("no band from {quantile}: {:#}", i["bands"]));
    let ms = b["stages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["stage"] == stage)
        .map_or(0.0, |s| s["mean_ms"].as_f64().unwrap());
    ms / b["mean_ms"].as_f64().unwrap()
}

/// The charts and the metrics beyond the totals (14.0) on labs whose truth is known: what was
/// injected is in the stage, the size, the level or the layer it belongs to.
#[test]
fn insight_shows_what_the_lab_injected() {
    let _one = ONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();

    // 3% of the requests wait 400 ms before they answer: the slowest are the server's.
    let (i, _) = insight(dir, &["lab://stragglers", "-d", "3s"]);
    assert!(share(&i, 0.99, "server") > 0.9, "{:#}", i["bands"]);
    assert_eq!(i["headroom"]["p99_stage"], "server");
    // Nothing was retried or thrown away, and it is said as zero.
    assert_eq!(i["layers"]["retry"]["retries_count"], 0);
    assert_eq!(i["efficiency"]["first_attempt_success_ratio"], 1.0);
    // Closed loop: the operations in the stages are the workers. (The first interval misses
    // the operations that began in the warm-up; the last, those the end cut.)
    let t = i["stage_timeline"].as_array().unwrap();
    let mid = &t[t.len() / 2];
    let ops: f64 = mid["ops_in_stage"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .sum();
    assert!((14.0..=16.5).contains(&ops), "16 workers, {ops} operations");

    // 20 ms, then 4 MiB/s a stream: the transfer is the time, and the rate is the lab's.
    let (i, _) = insight(dir, &["lab://lossy", "-d", "3s"]);
    assert!(share(&i, 0.0, "download") > 0.9, "{:#}", i["bands"]);
    let s = &i["sizes"][0];
    assert!(s["wait_p50_ms"].as_f64().unwrap() >= 20.0, "{s:#}");
    let rate = s["stream_mib_per_s"].as_f64().unwrap();
    assert!((3.0..=4.6).contains(&rate), "{s:#}");

    // 32 MiB/s a stream for uploads, which the socket's buffer hides from the send time.
    let (i, _) = insight(dir, &["lab://uplink", "-d", "3s"]);
    let s = i["sizes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["direction"] == "write")
        .unwrap();
    let rate = s["stream_mib_per_s"].as_f64().unwrap();
    assert!((10.0..=40.0).contains(&rate), "{s:#}");

    // A cap of 4 under 64 workers: the operations wait for its permits, all of it is in use,
    // and a few connections carry the requests.
    let (i, _) = insight(
        dir,
        &[
            "lab://throttle",
            "-d",
            "3s",
            "--set",
            "layers.concurrent_limit.http=4",
        ],
    );
    assert!(share(&i, 0.0, "queue") > 0.8, "{:#}", i["bands"]);
    let c = &i["layers"]["concurrent_limit"];
    assert_eq!(c["limit_count"], 4);
    assert!(c["waited_request_ratio"].as_f64().unwrap() > 0.9, "{c:#}");
    assert!(c["used_ratio"].as_f64().unwrap() > 0.7, "{c:#}");
    // Four at a time, not four in all: a request gives its permit back a moment before the pool
    // has its connection again, and one that starts in between dials (18 runs beside a busy
    // test suite had 4 to 6). Without the cap the 64 workers have one each.
    let used = i["connections"]["connections_count"].as_u64().unwrap();
    assert!((4..=12).contains(&used), "{:#}", i["connections"]);
    // A cap that is always full holds one or two levels: a curve needs three, and is left out
    // without them. None goes past the cap.
    let curve = i["inflight"]["points"].as_array();
    assert!(
        curve.is_none_or(|p| p.last().unwrap()["inflight_count"] == 4),
        "{:#}",
        i["inflight"]
    );

    // Four servers behind a queue, asked for up to 16: past about four, more in flight only
    // waits longer. Twelve seconds: each level is held for a fraction of the run, and the
    // service times are exponential. The wait has to grow by at least half of what the added
    // requests explain; the low estimate of that was 0.57 to 0.65 in most runs of four seconds,
    // and macOS CI now and then could not tell. In twelve it was 0.72 or more (63 runs).
    let (i, _) = insight(
        dir,
        &[
            "lab://queueing",
            "-d",
            "12s",
            "--set",
            "shape=step:40,380/1s",
        ],
    );
    let c = &i["inflight"];
    let knee = c["knee_count"].as_u64().unwrap_or(0);
    assert!((3..=8).contains(&knee), "{c:#}");

    // 4% 500s and 2% resets, retried after about a second: the retries are the tail, they
    // rescue the operations, and what they threw away is the injected share.
    let (i, r) = insight(dir, &["lab://flaky", "-d", "4s"]);
    assert_eq!(i["headroom"]["p99_stage"], "retry", "{:#}", i["bands"]);
    assert_eq!(
        i["layers"]["retry"]["retries_count"],
        r["resilience"]["retries_count"]
    );
    assert!(i["layers"]["retry"]["rescued_ops_count"].as_u64().unwrap() > 0);
    let e = &i["efficiency"];
    let wasted = e["wasted_request_ratio"].as_f64().unwrap();
    assert!((0.02..=0.12).contains(&wasted), "{e:#}");
    let clean = e["first_attempt_success_ratio"].as_f64().unwrap();
    assert!((0.85..0.99).contains(&clean), "{e:#}");

    // Every connection closes after one response: one lane, one request, and dialed.
    let (i, r) = insight(dir, &["lab://churn", "-d", "2s"]);
    let c = &i["connections"];
    assert_eq!(
        c["connections_count"].as_u64().unwrap(),
        r["connections"]["dialed_count"].as_u64().unwrap()
    );
    for l in c["lanes"].as_array().unwrap() {
        assert_eq!(l["requests_count"], 1, "{l:#}");
        assert!(l["dialed_at_s"].is_number(), "{l:#}");
    }

    // TailCut on the demo's stragglers: what it cut was asked again and succeeded.
    let (i, r) = insight(
        dir,
        &["lab://demo", "-d", "3s", "--set", "layers.tail_cut=on"],
    );
    let c = &i["layers"]["tail_cut"];
    assert_eq!(
        c["cut_requests_count"], r["resilience"]["tail_cuts_count"],
        "{c:#}"
    );
    assert!(c["rescued_ops_count"].as_u64().unwrap() > 0, "{c:#}");
}
