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
        if v["runs"][0]["report"]["replay"]["matched"] == true {
            break;
        }
        v = replay();
    }
    let r = &v["runs"][0]["report"];
    let c = &r["replay"];
    assert_eq!(c["matched"], true, "{c}");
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

/// A service that is not the one recorded: the replay says so, and `prove` refuses it.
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
    assert_eq!(r["replay"]["matched"], false, "{}", r["replay"]);
    let why = r["replay"]["reasons"].to_string();
    assert!(why.contains("p50"), "{why}");
    assert_ne!(r["verdict"]["level"], "ok", "{}", r["verdict"]);
    let id = v["runs"][0]["run_id"].as_str().unwrap();
    let o = oprobe(dir.path(), &["prove", id, "--with", "read.concurrent=2"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(
        stderr(&o).contains("does not match the recording"),
        "{}",
        stderr(&o)
    );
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
