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
//! - `lab_causes`: the lab's faults, on a quiet client and on one whose CPUs are all busy.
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

#[derive(Default)]
struct Tally {
    right: u32,
    unsure: u32,
    missed: u32,
    sure: u32,
    wrong: Vec<String>,
}

fn run(dir: &Path, args: &[&str]) -> Value {
    let o = Command::new(env!("CARGO_BIN_EXE_oprobe"))
        .env("OPROBE_DATA_DIR", dir.join("data"))
        .env("OPROBE_CONFIG", dir.join("config.toml"))
        .env_remove("OPROBE_OUTPUT")
        .args(["--color", "never", "-q", "run"])
        .args(args)
        .args(["--detail", "-o", "json"])
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&o.stdout).unwrap_or_default();
    let r = v["runs"][0]["report"].clone();
    assert!(
        r["findings"].is_array(),
        "oprobe run {args:?} gave no report: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    r
}

fn judge(case: &Case, report: &Value, busy: bool, t: &mut Tally) {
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
        // A client whose CPUs the test keeps busy is client bound.
        let known = Some(code) == case.cause
            || case.also.contains(&code)
            || (busy && code == "client_bound");
        if !known {
            t.wrong
                .push(format!("{}: {code}: {}", case.name, f["cause"]));
        }
    }
}

/// Runs every case, prints the table (`--nocapture`) and holds the gate.
fn measure(title: &str, cases: &[Case], shared: &[&str], busy: bool) {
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
            judge(case, &run(dir.path(), &args), busy, &mut t);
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
    measure("Lab, quiet client", &lab_cases(), &["-d", "2s"], false);
}

/// The same faults seen by a client that gets a fraction of its CPUs and reads every response
/// late: what a shared runner does, and what issue #68 was. Fewer findings are expected to be
/// right; none may be wrong and sure.
#[test]
fn lab_causes_on_a_busy_client() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let _busy = Busy::new();
    measure("Lab, busy client", &lab_cases(), &["-d", "2s"], true);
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
    measure(&title, &cases, &["-d", "10s"], false);
}
