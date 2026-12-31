//! The loop from production (12.0): an application's workload, recorded by `oprobe-trace`,
//! replayed by `oprobe run --replay`, and a remedy proved on the replay.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use oprobe::lab::{LabConfig, LabHandle, LabServer};
use serde_json::Value;

fn oprobe(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oprobe"))
        .env("OPROBE_DATA_DIR", dir.join("data"))
        .env("OPROBE_CONFIG", dir.join("config.toml"))
        .env_remove("OPROBE_OUTPUT")
        .env("AWS_ACCESS_KEY_ID", "oprobe-lab")
        .env("AWS_SECRET_ACCESS_KEY", "oprobe-lab-secret")
        .args(["--color", "never"])
        .args(args)
        .output()
        .unwrap()
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: {}\n{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    })
}

/// The replay `v` did what was recorded, and took as long.
fn as_recorded(v: &Value) -> bool {
    let c = &v["runs"][0]["report"]["replay"];
    c["matched"] == true && c["differs"].is_null()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// The service: every request takes 300 ms, far more than a busy test machine
/// adds, and is answered in full.
fn service() -> LabConfig {
    LabConfig {
        base_ttfb_delay: Duration::from_millis(300),
        ..Default::default()
    }
}

/// The size of the application's object `i`.
fn size(i: usize) -> usize {
    [900, 20_000, 150_000, 400_000][i % 4]
}

/// An application for `secs` seconds: 48 tasks that read whole objects, a range, several
/// ranges, a file's tail, stat, and write. Returns the trace file.
async fn application(dir: &Path, lab: &LabHandle, record: usize, secs: u64) -> PathBuf {
    let opts = [
        ("bucket", "app-bucket"),
        ("root", "/prod"),
        ("region", "us-east-1"),
        ("endpoint", lab.endpoint_url.as_str()),
        ("access_key_id", "oprobe-lab"),
        ("secret_access_key", "oprobe-lab-secret"),
        ("disable_config_load", "true"),
    ];
    let cfg = oprobe::trace::Config::default()
        .proxy(None)
        .record_workload(record);
    let (layer, handle) = oprobe::trace::layer(cfg);
    opendal::install_default();
    let op = opendal::Operator::via_iter("s3", opts.map(|(k, v)| (k.to_owned(), v.to_owned())))
        .unwrap()
        .layer(layer);
    for i in 0..20 {
        op.write(&format!("secret/k{i}"), vec![7u8; size(i)])
            .await
            .unwrap();
    }
    // What the application did before the recording is not part of it.
    handle.save_and_reset(dir.join("setup.oprobe")).unwrap();
    let end = Instant::now() + Duration::from_secs(secs);
    let tasks = (0..48usize).map(|w| {
        let op = op.clone();
        tokio::spawn(async move {
            let mut n = w;
            while Instant::now() < end {
                n += 7;
                let key = format!("secret/k{}", n % 20);
                let len = size(n % 20) as u64;
                match n % 10 {
                    0..=3 => drop(op.read(&key).await.unwrap()),
                    4 | 5 => {
                        let at = len / 3;
                        drop(op.read_with(&key).range(at..at + 500).await.unwrap());
                    }
                    6 => {
                        let r = op.reader(&key).await.unwrap();
                        let parts = r.fetch(vec![0..100, len / 2..len / 2 + 200]).await.unwrap();
                        assert_eq!(parts.len(), 2);
                    }
                    7 => {
                        let tail = opendal::BytesRange::suffix(300);
                        drop(op.read_with(&key).range(tail).await.unwrap());
                    }
                    8 => drop(op.stat(&key).await.unwrap()),
                    _ => drop(op.write(&key, vec![1u8; size(n % 20)]).await.unwrap()),
                }
                tokio::time::sleep(Duration::from_millis((n % 5) as u64)).await;
            }
        })
    });
    for t in tasks.collect::<Vec<_>>() {
        t.await.unwrap();
    }
    let file = dir.join("prod.oprobe");
    handle.save(&file).unwrap();
    file
}

/// The operator arguments of `lab`.
fn against(lab: &LabHandle) -> Vec<String> {
    [
        format!("endpoint={}", lab.endpoint_url),
        "region=us-east-1".into(),
    ]
    .into_iter()
    .flat_map(|o| ["--set".to_owned(), format!("options.{o}")])
    .collect()
}

fn run_args<'a>(file: &'a str, set: &'a [String], more: &[&'a str]) -> Vec<&'a str> {
    ["run", "s3://test-bucket/x", "--replay", file]
        .into_iter()
        .chain(set.iter().map(String::as_str))
        .chain(more.iter().copied())
        .collect()
}

/// The recorded workload replays with the recording's operations, bytes, requests and
/// latency; the file names no key; and a prove runs on it, judged on p99.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_workload_replays_and_proves() {
    let dir = tempfile::tempdir().unwrap();
    let lab = LabServer::spawn("127.0.0.1:0", service()).await.unwrap();
    let file = application(dir.path(), &lab, 100_000, 5).await;
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("/k1"), "a key is in the file");
    let doc: Value = serde_json::from_str(&text).unwrap();
    let ops = doc["workload"]["ops"].as_array().unwrap();
    assert!(ops.len() > 300, "{}", ops.len());
    let asked = |verb: &str| ops.iter().filter(|o| o["verb"] == verb).count() as u64;
    let read: u64 = ops
        .iter()
        .filter(|o| o["verb"].as_str().unwrap().starts_with("read"))
        .map(|o| o["bytes"].as_u64().unwrap_or(0))
        .sum();

    let f = file.to_str().unwrap();
    // The trace itself is not proved on: the refusal names the replay (a Windows path is quoted).
    let o = oprobe(dir.path(), &["prove", f]);
    assert_eq!(o.status.code(), Some(2));
    assert!(
        stderr(&o).contains(&format!(
            "oprobe run OPERATOR --replay {}",
            oprobe_core::model::spec::shell_quote(f)
        )),
        "{}",
        stderr(&o)
    );

    let set = against(&lab);
    let replay = || {
        let o = oprobe(dir.path(), &run_args(f, &set, &["--detail", "-o", "json"]));
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        json(&o)
    };
    // Latencies are compared: a machine busy with the other tests may need another try.
    let mut v = replay();
    for _ in 0..3 {
        if as_recorded(&v) {
            break;
        }
        v = replay();
    }
    let r = &v["runs"][0]["report"];
    let c = &r["replay"];
    assert!(as_recorded(&v), "{c}");
    // Where the README and the skill say it is: `run -o json` has it without `--detail`.
    assert_eq!(&v["runs"][0]["brief"]["replay"], c);
    assert_eq!(c["left_out_count"], 0, "{c}");
    assert_eq!(c["recorded"]["ops_count"], ops.len() as u64);
    assert_eq!(c["replayed"]["ops_count"], ops.len() as u64, "{c}");
    for verb in ["read.full", "read.range", "stat", "write"] {
        let got = r["verbs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["verb"] == verb)
            .unwrap_or_else(|| panic!("no {verb}"));
        assert_eq!(got["ops_count"], asked(verb), "{verb}");
    }
    assert_eq!(r["bytes"]["logical_read_bytes"], read, "the same ranges");
    assert_eq!(r["integrity"]["corrupted_count"], 0);
    assert_eq!(r["workload"]["preset"], "replay");

    // Proved on the replay: each pair on its own part of the log, judged on p99.
    let id = v["runs"][0]["run_id"].as_str().unwrap();
    let o = oprobe(
        dir.path(),
        &[
            "prove",
            id,
            "--with",
            "read.concurrent=2",
            "--pairs",
            "3",
            "-o",
            "json",
        ],
    );
    let p = json(&o);
    assert_eq!(p["objective"], "p99", "{}{p}", stderr(&o));
    let trials = p["trials"].as_array().unwrap();
    assert!(trials.len() >= 6, "{p}");
    for t in trials {
        assert!(t["ops_count"].as_u64().unwrap() > 20, "{t}");
    }

    // A file that changed is not the workload the run replayed.
    std::fs::write(
        &file,
        text.replacen("\"t_us\":", "\"t_us\": ", 1)
            .replace("\"bytes\":900", "\"bytes\":901"),
    )
    .unwrap();
    let o = oprobe(dir.path(), &["prove", id, "--with", "read.concurrent=2"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(
        stderr(&o).contains("changed since the run"),
        "{}",
        stderr(&o)
    );
}

/// A production application for 6 s: one of 16 objects of 1 MiB read whole every 20 ms, in
/// `parts` streams at once, on a service that sends each stream 1 MiB/s. One stream takes 1 s and
/// four 250 ms. The p99 is that of the three slowest reads: at 250 ms a read, a CI machine that
/// was late by 50 ms made it 21 % higher, and two equal traces were (rightly) too unsure to tell.
///
/// Recorded again when this machine stood still meanwhile: such a trace is rightly "not
/// comparable" (a macOS runner once froze for 0.3 s of 6), and says nothing of what is tested.
async fn production(file: &Path, lab: &LabHandle, parts: usize) {
    for _ in 0..5 {
        if production_once(file, lab, parts).await == 0.0 {
            return;
        }
    }
    panic!("this machine stood still in each of 5 recordings");
}

/// How long the client stood still, in ms.
async fn production_once(file: &Path, lab: &LabHandle, parts: usize) -> f64 {
    let opts = [
        ("bucket", "app-bucket"),
        ("root", "/prod"),
        ("region", "us-east-1"),
        ("endpoint", lab.endpoint_url.as_str()),
        ("access_key_id", "oprobe-lab"),
        ("secret_access_key", "oprobe-lab-secret"),
        ("disable_config_load", "true"),
    ];
    let cfg = oprobe::trace::Config::default()
        .proxy(None)
        .record_workload(10_000);
    let (layer, handle) = oprobe::trace::layer(cfg);
    opendal::install_default();
    let op = opendal::Operator::via_iter("s3", opts.map(|(k, v)| (k.to_owned(), v.to_owned())))
        .unwrap()
        .layer(layer);
    for i in 0..16 {
        op.write(&format!("k{i}"), vec![7u8; 1 << 20])
            .await
            .unwrap();
    }
    handle.save_and_reset(file.with_extension("setup")).unwrap();
    let start = tokio::time::Instant::now();
    let tasks: Vec<_> = (0..300u32)
        .map(|i| {
            let op = op.clone();
            tokio::spawn(async move {
                tokio::time::sleep_until(start + Duration::from_millis(20) * i).await;
                let key = format!("k{}", i % 16);
                let got = if parts > 1 {
                    op.read_with(&key)
                        .chunk((1 << 20) / parts)
                        .concurrent(parts)
                        .await
                } else {
                    op.read(&key).await
                };
                assert_eq!(got.unwrap().len(), 1 << 20);
            })
        })
        .collect();
    for t in tasks {
        t.await.unwrap();
    }
    handle.save(file).unwrap();
    handle.snapshot().client.stalled_ms
}

/// The whole loop of 13.0, from production back to production: record, replay, prove, save,
/// verify, deploy, record again, and be told whether it got better. The case of the run that
/// replayed the recording follows each step, and a deployment that did not help is not called
/// done.
#[tokio::test(flavor = "multi_thread")]
async fn the_loop_ends_with_whether_production_got_better() {
    let dir = tempfile::tempdir().unwrap();
    let slow_streams = LabConfig {
        stream_bandwidth_kib_s: Some(1024),
        ..Default::default()
    };
    let lab = LabServer::spawn("127.0.0.1:0", slow_streams).await.unwrap();
    let path = |n: &str| dir.path().join(n);
    let (before, after, same) = (
        path("before.oprobe"),
        path("after.oprobe"),
        path("same.oprobe"),
    );
    production(&before, &lab, 1).await;
    // Another day before any change: it says nothing about the change that follows.
    let earlier = path("earlier.oprobe");
    production(&earlier, &lab, 1).await;
    let f = before.to_str().unwrap();
    let set = against(&lab);
    let o = oprobe(dir.path(), &run_args(f, &set, &["-o", "json"]));
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let id = json(&o)["runs"][0]["run_id"].as_str().unwrap().to_owned();
    let op = path("op.toml");
    let o = oprobe(
        dir.path(),
        &[
            "prove",
            &id,
            "--with",
            "read.chunk=256KiB",
            "--with",
            "read.concurrent=4",
            "--save",
            op.to_str().unwrap(),
            "-o",
            "json",
        ],
    );
    let p = json(&o);
    assert_eq!(p["verdict"], "improved", "{}{p:#}", stderr(&o));
    let case = |id: &str| {
        let o = oprobe(dir.path(), &["show", id, "-o", "json"]);
        json(&o)
    };
    assert_eq!(case(&id)["case"]["state"], "saved");

    // The saved operator on the recorded workload: verified, and the next step is to deploy it.
    let verify = || {
        let argv = p["next"][0]["argv"].as_array().unwrap();
        let mut args: Vec<&str> = argv[1..].iter().map(|a| a.as_str().unwrap()).collect();
        args.extend(["-o", "json"]);
        let o = oprobe(dir.path(), &args);
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        json(&o)
    };
    let mut v = verify();
    if v["runs"][0]["verified"]["held"] == "unclear" {
        v = verify();
    }
    let deploy = format!(
        "oprobe show {} AFTER.oprobe",
        oprobe_core::model::spec::shell_quote(f)
    );
    let run = &v["runs"][0];
    assert_eq!(
        v["next"][0]["cli"], deploy,
        "{:#}{:#}{:#}",
        run["verified"], run["replay"], v["next"]
    );
    let shown = case(&id);
    assert_eq!(shown["case"]["state"], "verified", "{:#}", shown["case"]);
    assert_eq!(shown["next"][0]["cli"], deploy, "{:#}", shown["next"]);

    let compare = |a: &Path, b: &Path| {
        let o = oprobe(
            dir.path(),
            &[
                "show",
                a.to_str().unwrap(),
                b.to_str().unwrap(),
                "-o",
                "json",
            ],
        );
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        json(&o)["comparison"]["change"].clone()
    };
    // A trace from before the proof is compared, and leaves the case alone.
    let c = compare(&before, &earlier);
    assert_eq!(c["verdict"], "unchanged", "{c:#}");
    assert_eq!(case(&id)["case"]["state"], "verified");
    // Deployed, but production did not change (the old operator still runs): not holding, with
    // a next step.
    production(&same, &lab, 1).await;
    let c = compare(&before, &same);
    assert_eq!(c["verdict"], "unchanged", "{c:#}");
    let shown = case(&id);
    assert_eq!(shown["case"]["state"], "not_holding", "{:#}", shown["case"]);
    let text = String::from_utf8(oprobe(dir.path(), &["show", &id]).stdout).unwrap();
    assert!(text.contains("in production: unchanged"), "{text}");
    assert!(text.contains("roll it back"), "{text}");

    // Deployed: better, whatever the order the files are given in, and the case says so.
    production(&after, &lab, 4).await;
    let c = compare(&after, &before);
    assert_eq!(c["verdict"], "improved", "{c:#}");
    assert_eq!(c["before"], f, "{c:#}");
    assert!(c["p50"]["high"].as_f64().unwrap() < -0.4, "{c:#}");
    let shown = case(&id);
    assert_eq!(shown["case"]["state"], "observed", "{:#}", shown["case"]);
    let o = oprobe(dir.path(), &["show", f, after.to_str().unwrap()]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(text.contains("production: improved"), "{text}");
    assert!(text.contains("observed, not proven"), "{text}");
    // And rolled back: worse.
    let back = path("back.oprobe");
    production(&back, &lab, 1).await;
    let c = compare(&after, &back);
    assert_eq!(c["verdict"], "worse", "{c:#}");
}

/// `oprobe ARGS`, frozen (SIGSTOP) for `freeze` each time `every` passes once it has
/// printed `after`, `times` times: what a paused container or a sleeping laptop does.
#[cfg(unix)]
fn frozen(
    dir: &Path,
    args: &[&str],
    after: &str,
    every: Duration,
    freeze: Duration,
    times: usize,
) -> Output {
    use std::io::{BufRead, BufReader, Read};
    let mut child = Command::new(env!("CARGO_BIN_EXE_oprobe"))
        .env("OPROBE_DATA_DIR", dir.join("data"))
        .env("OPROBE_CONFIG", dir.join("config.toml"))
        .env_remove("OPROBE_OUTPUT")
        .args(["--color", "never"])
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = child.stdout.take().unwrap();
    let stdout = std::thread::spawn(move || {
        let mut v = Vec::new();
        out.read_to_end(&mut v).unwrap();
        v
    });
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut seen = String::new();
    while !seen.contains(after) && err.read_line(&mut seen).unwrap() > 0 {}
    let rest = std::thread::spawn(move || {
        err.read_to_string(&mut seen).unwrap();
        seen
    });
    let signal = |s: &str| {
        let id = child.id().to_string();
        assert!(
            Command::new("kill")
                .args([s, &id])
                .status()
                .unwrap()
                .success()
        );
    };
    for _ in 0..times {
        std::thread::sleep(every);
        signal("-STOP");
        std::thread::sleep(freeze);
        signal("-CONT");
    }
    Output {
        status: child.wait().unwrap(),
        stdout: stdout.join().unwrap(),
        stderr: rest.join().unwrap().into_bytes(),
    }
}

/// 13.0: a client that stood still is not a change that failed. The verifying run is frozen for
/// 1.5 s of its 4 s: it cannot tell, says so, and the case stays where it was (12.0: "short of
/// the proof", and the case was "not holding"). A frozen trial of a prove is measured again. And
/// a frozen baseline run does not leave every later run unable to tell: the prove's own baseline
/// trials replace it.
#[cfg(unix)]
#[test]
fn a_frozen_client_is_not_a_change_that_failed() {
    let dir = tempfile::tempdir().unwrap();
    let base = [
        "run",
        "lab://throttle",
        "-d",
        "4s",
        "--set",
        "warmup=0s",
        "-o",
        "json",
    ];
    let ms = Duration::from_millis;
    let o = frozen(dir.path(), &base, "dataset ready", ms(1_000), ms(600), 1);
    let id = json(&o)["runs"][0]["run_id"].as_str().unwrap().to_owned();
    let cap = "layers.concurrent_limit.http=8";
    let prove = [
        "prove",
        &id,
        "--with",
        cap,
        "--objective",
        "p99",
        "--trial",
        "1s",
        "-o",
        "json",
    ];
    // Frozen while its trials run: the ones it hit do not count.
    let o = frozen(dir.path(), &prove, "ETA", ms(900), ms(400), 5);
    let p = json(&o);
    assert_eq!(p["verdict"], "improved", "{}{p:#}", stderr(&o));
    assert!(
        p["notes"].to_string().contains("client itself stood still"),
        "{:#}",
        p["notes"]
    );
    let mut run = base.to_vec();
    run.extend(["--set", cap]);
    let o = frozen(dir.path(), &run, "dataset ready", ms(1_000), ms(1_500), 1);
    let v = json(&o);
    let ver = &v["runs"][0]["verified"];
    assert_eq!(ver["prove_id"], p["prove_id"], "{:#}", v["runs"][0]);
    assert_eq!(ver["held"], "unclear", "{ver:#}");
    assert!(
        ver["unclear_because"]
            .as_str()
            .unwrap()
            .contains("stood still"),
        "{ver:#}"
    );
    let shown = json(&oprobe(dir.path(), &["show", &id, "-o", "json"]));
    assert_eq!(shown["case"]["state"], "proved", "{:#}", shown["case"]);
    // Run again, as it says: the frozen baseline is not in the way. One run of a change that
    // holds is outside its 95 % prediction interval on the short side 1 time in 40, so one
    // `short` of three is allowed; two are not.
    let mut ver = serde_json::Value::Null;
    let mut short = 0;
    for _ in 0..3 {
        ver = json(&oprobe(dir.path(), &run))["runs"][0]["verified"].take();
        assert!(ver["baseline_trials_count"].as_u64() >= Some(2), "{ver:#}");
        short += usize::from(ver["held"] == "short");
        if short > 1 || ["within", "beyond"].contains(&ver["held"].as_str().unwrap()) {
            break;
        }
        eprintln!("not confirmed: {ver:#}");
    }
    assert!(
        ["within", "beyond"].contains(&ver["held"].as_str().unwrap()),
        "{ver:#}"
    );
}

/// A service that is not the one recorded (18.1): the same work at another distance can be
/// proved on, and the result says whose numbers it holds; other work is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_that_differs_from_its_recording_is_not_proved_on() {
    let dir = tempfile::tempdir().unwrap();
    let lab = LabServer::spawn("127.0.0.1:0", service()).await.unwrap();
    let file = application(dir.path(), &lab, 100_000, 3).await;
    let slower = LabConfig {
        base_ttfb_delay: Duration::from_millis(600),
        ..Default::default()
    };
    let other = LabServer::spawn("127.0.0.1:0", slower).await.unwrap();
    let set = against(&other);
    let o = oprobe(
        dir.path(),
        &run_args(file.to_str().unwrap(), &set, &["--detail", "-o", "json"]),
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v = json(&o);
    let r = &v["runs"][0]["report"];
    assert_eq!(r["replay"]["matched"], true, "{}", r["replay"]);
    let why = r["replay"]["differs"].to_string();
    assert!(why.contains("p50"), "{why}");
    assert!(
        r["warnings"].to_string().contains("this environment"),
        "{}",
        r["warnings"]
    );
    assert_ne!(r["verdict"]["level"], "ok", "{}", r["verdict"]);
    let id = v["runs"][0]["run_id"].as_str().unwrap();
    let o = oprobe(
        dir.path(),
        &["prove", id, "--with", "read.concurrent=2", "--pairs", "3"],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("this environment's numbers"), "{text}");

    // Each read in parts: another number of requests.
    let set = against(&lab);
    let more = ["--set", "read.chunk=16KiB", "--detail", "-o", "json"];
    let o = oprobe(dir.path(), &run_args(file.to_str().unwrap(), &set, &more));
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v = json(&o);
    let r = &v["runs"][0]["report"]["replay"];
    assert_eq!(r["matched"], false, "{r}");
    assert!(r["reasons"].to_string().contains("requests"), "{r}");
    let id = v["runs"][0]["run_id"].as_str().unwrap();
    let o = oprobe(dir.path(), &["prove", id, "--with", "read.concurrent=2"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(
        stderr(&o).contains("does not match the recording"),
        "{}",
        stderr(&o)
    );
}

/// 18.2: tasks that share one chunked `Reader` and read the same bytes (a file's footer): each
/// read is an operation, recorded at its time, and the replay sends as many. 18.1 recorded all
/// of them as one.
#[tokio::test(flavor = "multi_thread")]
async fn reads_through_a_shared_reader_replay_as_they_were_sent() {
    let dir = tempfile::tempdir().unwrap();
    let lab = LabServer::spawn("127.0.0.1:0", service()).await.unwrap();
    let opts = [
        ("bucket", "app-bucket"),
        ("root", "/prod"),
        ("region", "us-east-1"),
        ("endpoint", lab.endpoint_url.as_str()),
        ("access_key_id", "oprobe-lab"),
        ("secret_access_key", "oprobe-lab-secret"),
        ("disable_config_load", "true"),
    ];
    let cfg = oprobe::trace::Config::default()
        .proxy(None)
        .record_workload(10_000);
    let (layer, handle) = oprobe::trace::layer(cfg);
    opendal::install_default();
    let op = opendal::Operator::via_iter("s3", opts.map(|(k, v)| (k.to_owned(), v.to_owned())))
        .unwrap()
        .layer(layer);
    op.write("table", vec![7u8; 1 << 20]).await.unwrap();
    let file = dir.path().join("prod.oprobe");
    handle.save_and_reset(file.with_extension("setup")).unwrap();
    let reader = op.reader_with("table").chunk(256 << 10).await.unwrap();
    let reader = std::sync::Arc::new(reader);
    let start = tokio::time::Instant::now();
    let tasks: Vec<_> = (0..120u32)
        .map(|i| {
            let reader = reader.clone();
            tokio::spawn(async move {
                tokio::time::sleep_until(start + Duration::from_millis(20) * i).await;
                let footer = (1 << 20) - 4096..1 << 20;
                assert_eq!(reader.read(footer).await.unwrap().len(), 4096);
            })
        })
        .collect();
    for t in tasks {
        t.await.unwrap();
    }
    drop(reader);
    handle.save(&file).unwrap();
    let set = against(&lab);
    let f = file.to_str().unwrap();
    let o = oprobe(dir.path(), &run_args(f, &set, &["-o", "json", "--detail"]));
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v = json(&o);
    let r = &v["runs"][0]["report"];
    for side in ["recorded", "replayed"] {
        let c = &r["replay"][side];
        assert_eq!(c["ops_count"], 120, "{side}: {:#}", r["replay"]);
        assert_eq!(c["requests_count"], 120, "{side}: {:#}", r["replay"]);
    }
    assert!(as_recorded(&v), "{:#}", r["replay"]);
}

/// Recording is opt-in, a full log replays up to where it is complete, and what the file
/// says cannot be overridden.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_needs_a_recording_and_keeps_to_it() {
    let dir = tempfile::tempdir().unwrap();
    let lab = LabServer::spawn("127.0.0.1:0", service()).await.unwrap();
    let off = application(dir.path(), &lab, 0, 1).await;
    assert!(
        !std::fs::read_to_string(&off)
            .unwrap()
            .contains("\"workload\"")
    );
    let f = off.to_str().unwrap();
    let o = oprobe(dir.path(), &["run", "memory://", "--replay", f]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("records no workload"), "{}", stderr(&o));

    let full = application(dir.path(), &lab, 100, 2).await;
    let f = full.to_str().unwrap();
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&full).unwrap()).unwrap();
    let complete_ms = doc["workload"]["complete_us"].as_u64().unwrap() / 1000;
    assert!(
        complete_ms < 1500,
        "100 operations take less: {complete_ms}"
    );
    let o = oprobe(dir.path(), &["run", "memory://", "--replay", f, "-d", "1m"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("less than"), "{}", stderr(&o));
    for set in [
        "rate=5",
        "objects=3",
        "mix=[{\"op\":\"stat\"}]",
        "shape=diurnal",
    ] {
        let o = oprobe(
            dir.path(),
            &["run", "memory://", "--replay", f, "--set", set],
        );
        assert_eq!(o.status.code(), Some(2), "{set}: {}", stderr(&o));
    }
    let o = oprobe(
        dir.path(),
        &["run", "memory://", "--replay", f, "--dry-run"],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let o = oprobe(
        dir.path(),
        &["run", "memory://", "--replay", f, "--read-only"],
    );
    assert_eq!(o.status.code(), Some(5), "{}", stderr(&o));
}

/// An application whose unit of work, a scan, stats an object and reads it in three ranges:
/// one after another, or (`at_once`) together. It says how its operator is built.
/// Recorded again when this machine stood still, as [`production`] is.
async fn scans(dir: &Path, lab: &LabHandle, name: &str, at_once: bool) -> PathBuf {
    for _ in 0..5 {
        let (file, stalled_ms) = scans_once(dir, lab, name, at_once).await;
        if stalled_ms == 0.0 {
            return file;
        }
    }
    panic!("this machine stood still in each of 5 recordings");
}

async fn scans_once(dir: &Path, lab: &LabHandle, name: &str, at_once: bool) -> (PathBuf, f64) {
    let opts = [
        ("bucket", "app-bucket"),
        ("root", "/prod"),
        ("region", "us-east-1"),
        ("endpoint", lab.endpoint_url.as_str()),
        ("access_key_id", "oprobe-lab"),
        ("secret_access_key", "oprobe-lab-secret"),
        ("disable_config_load", "true"),
    ];
    let cfg = oprobe::trace::Config::default()
        .proxy(None)
        .record_workload(100_000)
        .declare("layers.retry.max_times", 7)
        .declare("layers.no_such_layer", 1);
    let (layer, handle) = oprobe::trace::layer(cfg);
    opendal::install_default();
    let op = opendal::Operator::via_iter("s3", opts.map(|(k, v)| (k.to_owned(), v.to_owned())))
        .unwrap()
        .layer(layer);
    for i in 0..8 {
        op.write(&format!("k{i}"), vec![7u8; 60_000]).await.unwrap();
    }
    handle.save_and_reset(dir.join("setup.oprobe")).unwrap();
    let end = Instant::now() + Duration::from_secs(4);
    let tasks = (0..32usize).map(|w| {
        let op = op.clone();
        tokio::spawn(async move {
            let mut n = w;
            while Instant::now() < end {
                n += 7;
                let key = format!("k{}", n % 8);
                oprobe::trace::label("scan", async {
                    op.stat(&key).await.unwrap();
                    let read = |i: u64| {
                        let (op, key) = (&op, &key);
                        async move {
                            let at = i * 20_000;
                            op.read_with(key).range(at..at + 5_000).await.unwrap()
                        }
                    };
                    if at_once {
                        tokio::join!(read(0), read(1), read(2));
                    } else {
                        for i in 0..3 {
                            read(i).await;
                        }
                    }
                })
                .await;
            }
        })
    });
    for t in tasks.collect::<Vec<_>>() {
        t.await.unwrap();
    }
    let file = dir.join(name);
    handle.save(&file).unwrap();
    (file, handle.snapshot().client.stalled_ms)
}

/// 15.0: what somebody waits for is a unit of work, not an operation. Its waits are pointed
/// out, two traces are compared by it, and a replay keeps its order and is proved on by it.
#[tokio::test(flavor = "multi_thread")]
async fn a_unit_of_work_is_explained_compared_and_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = LabConfig {
        base_ttfb_delay: Duration::from_millis(100),
        ..Default::default()
    };
    let lab = LabServer::spawn("127.0.0.1:0", cfg).await.unwrap();
    let serial = scans(dir.path(), &lab, "serial.oprobe", false).await;
    let at_once = scans(dir.path(), &lab, "at-once.oprobe", true).await;
    let (f, g) = (serial.to_str().unwrap(), at_once.to_str().unwrap());

    // What the trace says of itself: three reads, two of them sent only after another.
    let finding = |r: &Value, code: &str| {
        let all = r["findings"].as_array().unwrap();
        all.iter().find(|x| x["code"] == code).cloned()
    };
    let v = json(&oprobe(dir.path(), &["show", f, "-o", "json"]));
    let r = if v["report"].is_object() {
        &v["report"]
    } else {
        &v
    };
    let u = &r["units"][0];
    assert_eq!(u["label"], "scan", "{v}");
    assert_eq!(
        (&u["ops_per_unit_mean"], &u["waiting_reads_per_unit_mean"]),
        (&4.0.into(), &2.0.into())
    );
    let waits = finding(r, "serial_reads").expect("the serial reads");
    let said = waits["evidence"]["text"].as_str().unwrap();
    assert!(said.starts_with("2 of the reads of a `scan`"), "{said}");
    assert!(
        said.contains("not whether a read needed the one before it"),
        "{said}"
    );
    assert!(
        waits["remedy"]["path"].is_null(),
        "no layer does it: {waits}"
    );
    assert!(finding(r, "repeated_reads").is_some(), "{r}");
    let warned = r["warnings"].to_string();
    assert!(warned.contains("layers.no_such_layer"), "{warned}");
    let text = oprobe(dir.path(), &["show", f, "--detail"]);
    let text = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(
        text.contains("UNITS OF WORK") && text.contains("THE ORDER IN ONE `scan`"),
        "{text}"
    );
    let v = json(&oprobe(dir.path(), &["show", g, "-o", "json"]));
    let r = if v["report"].is_object() {
        &v["report"]
    } else {
        &v
    };
    assert!(finding(r, "serial_reads").is_none(), "{r}");

    // The code changed: the scan is faster by about half, whatever became of its operations.
    let o = oprobe(dir.path(), &["show", f, g]);
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        text.contains("production, by unit of work: improved (p50 -"),
        "{text}"
    );

    // Replayed on what the application declared, step after step.
    let set = against(&lab);
    let mut v = Value::Null;
    for _ in 0..4 {
        let o = oprobe(dir.path(), &run_args(f, &set, &["--detail", "-o", "json"]));
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        v = json(&o);
        if as_recorded(&v) {
            break;
        }
    }
    let r = &v["runs"][0]["report"];
    let c = &r["replay"];
    assert!(as_recorded(&v), "{c}");
    let (was, is) = (&c["units"]["recorded"], &c["units"]["replayed"]);
    assert_eq!(was["units_count"], is["units_count"], "{c}");
    let ratio = is["p50_ms"].as_f64().unwrap() / was["p50_ms"].as_f64().unwrap();
    assert!((0.9..1.1).contains(&ratio), "{c}");
    let layers = &r["spec"]["profile"]["operator"]["layers"];
    assert_eq!(layers["retry"]["max_times"], 7, "{layers}");
    assert!(
        finding(r, "repeated_reads").is_some(),
        "lost by the replay: {}",
        r["findings"]
    );

    // A proof is judged on the time a unit takes.
    let id = v["runs"][0]["run_id"].as_str().unwrap();
    // The run read back from its file still shows how its units ran.
    let text = oprobe(dir.path(), &["show", id, "--detail"]);
    let text = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(text.contains("UNITS IN PROGRESS"), "{text}");
    let args = [
        "prove",
        id,
        "--with",
        "layers.cache=true",
        "--pairs",
        "3",
        "-o",
        "json",
    ];
    let o = oprobe(dir.path(), &args);
    let p = json(&o);
    let trials = p["trials"].as_array().unwrap();
    assert!(!trials.is_empty(), "{}{p}", stderr(&o));
    assert_eq!(p["objective"], "unit_mean", "{p}");
    for t in trials {
        // Enough of them to tell how long one takes on average.
        assert!(t["units_count"].as_u64().unwrap() >= 15, "{t}");
        assert!(t["unit_mean_error_ratio"].as_f64().unwrap() <= 0.1, "{t}");
        assert!(t["p99_ms"].as_f64() >= t["unit_p50_ms"].as_f64(), "{t}");
    }
    assert!(
        p["notes"].to_string().contains("a unit's p50"),
        "{}",
        p["notes"]
    );
}
