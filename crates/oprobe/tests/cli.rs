//! The 6.0 CLI contract (design v6 §8): four commands and the bare app, JSON output validated
//! against the checked-in schemas, classified errors and exit codes, safety rails, the run
//! store and the operator argument. Every invocation uses its own config and data directory.
//!
//! Regenerate `schemas/` with `OPROBE_BLESS=1 cargo test --test cli`.

use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn data(&self) -> PathBuf {
        self.path("data")
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_oprobe"));
        c.env("OPROBE_DATA_DIR", self.data())
            .env("OPROBE_CONFIG", self.path("config.toml"))
            .env_remove("OPROBE_OUTPUT")
            .args(["--color", "never"]);
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }

    fn runs(&self) -> Vec<PathBuf> {
        match std::fs::read_dir(self.data().join("runs")) {
            Ok(rd) => rd
                .map(|e| e.unwrap().path())
                .filter(|p| p.extension().is_some_and(|e| e == "oprobe"))
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

/// A short, small workload.
const SMALL: &[&str] = &[
    "--preset",
    "small-files",
    "--objects",
    "4",
    "--object-size",
    "16KiB",
    "-c",
    "2",
    "-d",
    "300ms",
    "--set",
    "warmup=0s",
];

fn run_args<'a>(operators: &[&'a str], extra: &[&'a str]) -> Vec<&'a str> {
    let mut v = vec!["run"];
    v.extend_from_slice(operators);
    v.extend_from_slice(SMALL);
    v.extend_from_slice(extra);
    v
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout)
        .unwrap_or_else(|e| panic!("not one JSON document ({e}): {}\n{}", stdout(o), stderr(o)))
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn error_code(o: &Output) -> String {
    json(o)["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn bless() -> bool {
    std::env::var_os("OPROBE_BLESS").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Validate `v` against the registered schema `name` (`sub`: a JSON pointer into `v`).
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
    assert!(errors.is_empty(), "{name}: {errors:#?}\n{v:#}");
}

/// 10.x schemas had `$id`s under `…/schemas/9/`, a path that never existed. Each now names its
/// checked-in file at this version's tag, so a validator (or a person) can fetch it.
#[test]
fn every_schema_id_is_its_file_at_this_versions_tag() {
    let base = format!(
        "https://raw.githubusercontent.com/hxddh/oprobe/v{}/schemas/",
        env!("CARGO_PKG_VERSION")
    );
    for name in oprobe::cli::schema::names() {
        let file = format!("{name}.json");
        assert!(root().join("schemas").join(&file).is_file(), "{file}");
        assert_eq!(oprobe::cli::schema::id_of(name), format!("{base}{file}"));
    }
}

#[test]
fn checked_in_schemas_match_the_code() {
    let dir = root().join("schemas");
    let mut stale = Vec::new();
    let names = oprobe::cli::schema::names();
    assert_eq!(
        names,
        [
            "report",
            "run",
            "plan",
            "prove",
            "prove-plan",
            "show",
            "run-list",
            "removed",
            "lab",
            "operator",
            "error"
        ]
    );
    for name in &names {
        let v = oprobe::cli::schema::schema(name).unwrap();
        assert_eq!(v["$id"], oprobe::cli::schema::id_of(name));
        let want = serde_json::to_string_pretty(&v).unwrap() + "\n";
        let path = dir.join(format!("{name}.json"));
        let have = std::fs::read_to_string(&path).unwrap_or_default();
        if have.replace("\r\n", "\n") != want {
            if bless() {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, want).unwrap();
            } else {
                stale.push(path.display().to_string());
            }
        }
    }
    // Nothing else in schemas/.
    for e in std::fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        let stem = p.file_stem().unwrap().to_string_lossy().into_owned();
        if !names.contains(&stem.as_str()) {
            if bless() {
                std::fs::remove_file(&p).unwrap();
            } else {
                stale.push(p.display().to_string());
            }
        }
    }
    assert!(
        stale.is_empty(),
        "schemas/ is out of date: {stale:?}\nregenerate with `OPROBE_BLESS=1 cargo test --test cli`"
    );
}

#[test]
fn run_saves_the_run_and_prints_one_json_document() {
    let env = Env::new();
    let o = env.run(&run_args(&["memory://"], &["-o", "json"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v = json(&o);
    validate("run", &v);
    // The brief by default (10.0 P2.5): the verdict, the key numbers, every finding with its
    // remedy path and next step as argv. The full report is `--detail`.
    let brief = &v["runs"][0]["brief"];
    assert_eq!(brief["target"], "memory://", "{brief:#}");
    assert_eq!(brief["preset"], "small-files");
    assert!(brief["verdict"]["headline"].is_string(), "{brief:#}");
    assert!(brief["numbers"]["goodput_ops_per_s"].as_f64().unwrap() > 0.0);
    assert!(brief["findings"].is_array());
    assert!(v["runs"][0].get("report").is_none(), "{v:#}");
    assert!(stdout(&o).len() < 16 * 1024, "{} bytes", stdout(&o).len());
    let o = env.run(&run_args(&["memory://"], &["-o", "json", "--detail"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v = json(&o);
    validate("run", &v);
    let run = &v["runs"][0];
    let report = &run["report"];
    validate("report", report);
    assert_eq!(report["schema"], "oprobe.report/11");
    assert_eq!(report["spec"]["operator_ref"], "memory://");
    assert_eq!(report["spec"]["profile"]["operator"]["url"], "memory://");
    assert_eq!(report["workload"]["preset"], "small-files");
    assert!(v["next"].is_array() && v["warnings"].is_array());
    assert_eq!(env.runs().len(), 2);
    // The run file is oprobe.run/11 and opens with `show`.
    let id = run["run_id"].as_str().unwrap();
    let o = env.run(&["show", id, "-o", "json"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let s = json(&o);
    validate("show", &s);
    validate("report", &s["report"]);
    assert_eq!(s["report"]["run"]["id"], id);
    assert!(s["requests_count"].as_u64().unwrap() > 0);
    // Every finding names a 6.0 code and its next command is a real 6.0 command.
    for f in report["findings"].as_array().unwrap() {
        let code = f["code"].as_str().unwrap();
        assert!(oprobe::analysis::findings::CODES.contains(&code), "{code}");
        if let Some(n) = f["remedy"]["next"].as_str() {
            assert!(
                n.starts_with("oprobe prove ") || n.starts_with("oprobe show "),
                "{n}"
            );
        }
    }
    for n in v["next"].as_array().unwrap() {
        let cli = n["cli"].as_str().unwrap();
        let cmd = cli.split_whitespace().nth(1).unwrap();
        assert!(["run", "prove", "show", "lab"].contains(&cmd), "{cli}");
    }
    // Text output is the brief (not JSON), naming the run.
    let o = env.run(&run_args(&["memory://"], &[]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let t = stdout(&o);
    assert!(serde_json::from_str::<Value>(&t).is_err());
    assert!(t.lines().count() <= 30, "the brief is one screen: {t}");
}

#[test]
fn several_operators_run_one_after_another_on_the_same_workload() {
    let env = Env::new();
    let o = env.run(&run_args(
        &["memory://", "lab://clean"],
        &["-o", "json", "--detail"],
    ));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v = json(&o);
    let runs = v["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["report"]["spec"]["operator_ref"], "memory://");
    assert_eq!(runs[1]["report"]["spec"]["operator_ref"], "lab://clean");
    assert_eq!(
        runs[0]["report"]["spec"]["seed"],
        runs[1]["report"]["spec"]["seed"]
    );
    assert_eq!(env.runs().len(), 2);
    // One comparison: a row per operator, and how each differs from the first.
    let cmp = &v["comparison"];
    let rows = cmp["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["operator"], "lab://clean");
    for k in [
        "goodput_ops_per_s",
        "p50_ms",
        "p99_ms",
        "throttled_request_ratio",
        "failed_ops_count",
    ] {
        assert!(rows[0][k].is_number(), "{k}: {cmp}");
    }
    let d = cmp["differences"][0].as_str().unwrap();
    assert!(d.contains("service"), "{d}");
    // The same service with a layer changed differs in layers.
    let op = env.path("cap.toml");
    std::fs::write(
        &op,
        "url = \"memory://\"\n[layers]\nconcurrent_limit = { operations = 2 }\n",
    )
    .unwrap();
    let o = env.run(&run_args(
        &["memory://", op.to_str().unwrap()],
        &["-o", "json"],
    ));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let d = json(&o)["comparison"]["differences"][0]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(d.contains("layers") && !d.contains("service"), "{d}");
    // One run alone has no comparison.
    let o = env.run(&run_args(&["memory://"], &["-o", "json"]));
    assert!(json(&o)["comparison"].is_null());
}

#[test]
fn operators_come_from_urls_files_and_the_config() {
    let env = Env::new();
    let op = env.path("op.toml");
    std::fs::write(
        &op,
        "url = \"memory://\"\n[layers]\nconcurrent_limit = { operations = 4 }\ntail_cut = true\n[read]\nconcurrent = 2\n",
    )
    .unwrap();
    let o = env.run(&run_args(
        &[op.to_str().unwrap()],
        &[
            "--set",
            "layers.retry.max_times=5",
            "-o",
            "json",
            "--detail",
        ],
    ));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let spec = &json(&o)["runs"][0]["report"]["spec"]["profile"]["operator"];
    validate("operator", spec);
    assert_eq!(spec["layers"]["concurrent_limit"]["operations"], 4);
    assert_eq!(spec["layers"]["retry"]["max_times"], 5);
    assert_eq!(spec["read"]["concurrent"], 2);
    std::fs::write(
        env.path("config.toml"),
        "[operators.mem]\nurl = \"memory://\"\n[operators.mem.layers]\ncache = { memory = \"8MiB\" }\n",
    )
    .unwrap();
    let o = env.run(&run_args(&["mem"], &["-o", "json", "--detail"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let r = &json(&o)["runs"][0]["report"];
    assert_eq!(r["spec"]["operator_ref"], "mem");
    assert_eq!(
        r["spec"]["profile"]["operator"]["layers"]["cache"]["memory"],
        "8MiB"
    );
    // An unknown name, a mistyped path, a missing file.
    let o = env.run(&run_args(&["men"], &["-o", "json"]));
    assert_eq!(code(&o), 2);
    assert_eq!(error_code(&o), "usage.unknown_target");
    assert!(json(&o)["error"]["hint"].as_str().unwrap().contains("mem"));
    let o = env.run(&run_args(
        &["memory://"],
        &["--set", "layers.retry.max_tims=5", "-o", "json"],
    ));
    assert_eq!(code(&o), 2);
    assert!(
        json(&o)["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("layers.retry.max_times")
    );
    let o = env.run(&run_args(&["nope.toml"], &["-o", "json"]));
    assert_eq!(code(&o), 2, "{}", stdout(&o));
}

#[test]
fn show_lists_groups_and_removes_runs() {
    let env = Env::new();
    for _ in 0..2 {
        let o = env.run(&run_args(&["memory://"], &["-q"]));
        assert_eq!(code(&o), 0, "{}", stderr(&o));
    }
    let o = env.run(&["show", "--list", "-o", "json"]);
    assert_eq!(code(&o), 0);
    let v = json(&o);
    validate("run-list", &v);
    assert_eq!(v["total_count"], 2);
    let first = v["runs"][0]["id"].as_str().unwrap().to_owned();
    for by in ["stage", "api", "conn"] {
        let o = env.run(&["show", "last", "--by", by, "-o", "json"]);
        assert_eq!(code(&o), 0, "{}", stderr(&o));
        let shown = json(&o);
        validate("show", &shown);
        let b = &shown["by"];
        assert_eq!(b["by"], by);
        assert!(!b["groups"].as_array().unwrap().is_empty(), "{b}");
    }
    let detail = stdout(&env.run(&["show", "last", "--detail"]));
    assert!(detail.len() > stdout(&env.run(&["show", "last"])).len());
    // The text names the run's file, to hand a teammate.
    let file = detail
        .lines()
        .find_map(|l| l.strip_prefix("file: "))
        .expect("a file: line");
    assert!(
        file.ends_with(".oprobe") && std::path::Path::new(file).is_file(),
        "{file}"
    );
    let o = env.run(&["show", "--rm", &first, "-o", "json"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let rem = json(&o);
    validate("removed", &rem);
    assert_eq!(rem["removed"][0], first.as_str());
    assert_eq!(env.runs().len(), 1);
    // `-n` without `--list` is refused by clap.
    let o = env.run(&["show", "-n", "5", "-o", "json"]);
    assert_eq!(code(&o), 2);
    assert_eq!(error_code(&o), "usage.invalid_argument");
    let o = env.run(&["show", "no-such-run", "-o", "json"]);
    assert_eq!(code(&o), 2);
    assert_eq!(error_code(&o), "usage.unknown_run");
}

#[test]
fn show_recomputes_a_time_range_from_the_rows() {
    let env = Env::new();
    let o = env.run(&run_args(&["memory://"], &["-q"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let whole = json(&env.run(&["show", "last", "--since", "0s", "-o", "json"]));
    let all = whole["range"]["ops_count"].as_u64().unwrap();
    assert!(all > 0, "{}", whole["range"]);
    let o = env.run(&[
        "show", "last", "--since", "100ms", "--until", "200ms", "-o", "json",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v = json(&o);
    let r = &v["range"];
    assert_eq!(r["since_s"], 0.1);
    assert_eq!(r["until_s"], 0.2);
    let part = r["ops_count"].as_u64().unwrap();
    assert!(part > 0 && part < all, "{part} of {all}");
    assert!(r["p99_ms"].as_f64().unwrap() > 0.0);
    assert!(!r["apis"].as_array().unwrap().is_empty());
    // The whole report is still there; without the flags there is no range.
    validate("show", &v);
    validate("report", &v["report"]);
    assert!(
        json(&env.run(&["show", "last", "-o", "json"]))
            .get("range")
            .is_none()
    );
    let text = stdout(&env.run(&[
        "show", "last", "--since", "100ms", "--until", "200ms", "--color", "never",
    ]));
    assert!(text.contains("0.1–0.2 s of the"), "{text}");
    assert!(text.contains("Requests by API"), "{text}");
    // `--by` groups only the range's requests.
    let by = json(&env.run(&[
        "show", "last", "--since", "100ms", "--until", "200ms", "--by", "api", "-o", "json",
    ]));
    let n: u64 = by["by"]["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["requests_count"].as_u64().unwrap())
        .sum();
    assert_eq!(n, r["requests_count"].as_u64().unwrap());
    let by_text = stdout(&env.run(&[
        "show", "last", "--since", "100ms", "--until", "200ms", "--by", "api", "--color", "never",
    ]));
    assert!(by_text.contains("0.1–0.2 s of the"), "{by_text}");
    // A backwards range is a usage error.
    let o = env.run(&[
        "show", "last", "--since", "2s", "--until", "1s", "-o", "json",
    ]);
    assert_eq!(code(&o), 2);
    assert_eq!(error_code(&o), "usage.invalid_argument");
}

#[test]
fn errors_are_classified_with_exit_codes() {
    let env = Env::new();
    let o = env.run(&["run", "ftp://x", "-o", "json"]);
    assert_eq!(code(&o), 2);
    validate("error", &json(&o));
    // clap errors follow the output mode.
    let o = env.run(&["run", "-o", "json"]);
    assert_eq!(code(&o), 2);
    assert_eq!(error_code(&o), "usage.invalid_argument");
    let o = env.run(&["run"]);
    assert_eq!(code(&o), 2);
    assert!(o.stdout.is_empty() && stderr(&o).contains("OPERATOR"));
    let o = env.run(&["run", "memory://", "--preset", "nope", "-o", "json"]);
    assert_eq!(code(&o), 2);
    assert!(
        json(&o)["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("small-files")
    );
    // Text errors: message, hint and code on stderr.
    let o = env.run(&["show", "nothing"]);
    assert_eq!(code(&o), 2);
    let e = stderr(&o);
    assert!(
        e.contains("error:") && e.contains("(usage.unknown_run)"),
        "{e}"
    );
}

#[test]
fn safety_rails_refuse_or_stop_runs() {
    let env = Env::new();
    // --read-only: a generated dataset would be written (exit 5).
    let o = env.run(&run_args(&["memory://"], &["--read-only", "-o", "json"]));
    assert_eq!(code(&o), 5, "{}", stdout(&o));
    assert_eq!(error_code(&o), "safety.read_only");
    // A request budget stops the run (exit 4) and keeps the partial run.
    let o = env.run(&[
        "run",
        "memory://",
        "-d",
        "5s",
        "--set",
        "warmup=0s",
        // The dataset's upload (about 260 requests) is charged too: the window gets the rest.
        "--max-requests",
        "400",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o), 4, "{}", stdout(&o));
    assert_eq!(error_code(&o), "safety.budget_exceeded");
    // It stops at the limit, not one past it.
    let msg = json(&o)["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        msg.contains("(limit 400)") && !msg.contains("401 requests"),
        "{msg}"
    );
    // The partial run is Review (not Critical), leads with why it cannot be judged, and
    // prove refuses it.
    let o = env.run(&["show", "last", "-o", "json"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let r = &json(&o)["report"];
    assert_eq!(r["verdict"]["level"], "review", "{}", r["verdict"]);
    assert_eq!(r["findings"][0]["code"], "invalid_run", "{}", r["findings"]);
    let o = env.run(&["prove", "last", "-o", "json"]);
    assert_eq!(code(&o), 2, "{}", stdout(&o));
    assert_eq!(error_code(&o), "usage.invalid_argument");
    let e = json(&o);
    validate("error", &e);
    assert!(
        e["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cannot be judged"),
        "{e}"
    );
    // --dry-run: the plan of every operator; nothing is written.
    let env = Env::new();
    let o = env.run(&run_args(
        &["memory://", "lab://clean"],
        &["--dry-run", "-o", "json"],
    ));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v = json(&o);
    validate("plan", &v);
    assert_eq!(v["plans"].as_array().unwrap().len(), 2);
    assert!(v["plans"][0]["estimated_requests_count"].as_u64().unwrap() > 0);
    assert!(env.runs().is_empty());
    // The plan states its budgets and warns when it would spend one (6.3.0 planned 6 541
    // requests under --max-requests 500 without a word).
    let o = env.run(&run_args(
        &["memory://"],
        &["--dry-run", "--max-requests", "5", "-o", "json"],
    ));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v = json(&o);
    validate("plan", &v);
    assert_eq!(v["plans"][0]["budgets"]["max_requests_count"], 5);
    let warnings = v["warnings"].to_string();
    assert!(warnings.contains("--max-requests"), "{v}");
    let t = stdout(&env.run(&run_args(
        &["memory://"],
        &["--dry-run", "--max-requests", "5"],
    )));
    assert!(t.contains("budgets ≤ 5 requests"), "{t}");
    assert!(
        t.contains("warning:") && t.contains("request budget"),
        "{t}"
    );
    assert!(env.runs().is_empty());
}

#[test]
fn demo_is_run_lab_demo() {
    let env = Env::new();
    let o = env.run(&[
        "demo",
        "-d",
        "1s",
        "--set",
        "warmup=0s",
        "-o",
        "json",
        "--detail",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let r = &json(&o)["runs"][0]["report"];
    assert_eq!(r["spec"]["operator_ref"], "lab://demo");
    // The demo lab's stragglers wait 250 ms for their first byte.
    let slowest_ttfb = r["apis"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["stages"]["ttfb"]["max_ms"].as_f64())
        .fold(0.0, f64::max);
    assert!(slowest_ttfb >= 250.0, "{r}");
}

/// 10.0 P2.2: a duration budget that cannot hold the warmup and a second of the window is
/// refused before anything is sent, with the size it needs (9.x ran, and saved a run too short
/// to judge).
#[test]
fn a_duration_budget_too_small_to_judge_is_refused_upfront() {
    let env = Env::new();
    let o = env.run(&[
        "run",
        "lab://clean",
        "--set",
        "warmup=2s",
        "--max-duration",
        "2s",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o), 4, "{}\n{}", stdout(&o), stderr(&o));
    assert_eq!(error_code(&o), "safety.budget_exceeded");
    let e = json(&o);
    let msg = e["error"]["message"].as_str().unwrap();
    assert!(msg.contains("needs at least 3s"), "{msg}");
    assert!(
        e["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("--max-duration"),
        "{e}"
    );
    // Nothing ran: no run was saved.
    let o = env.run(&["show", "--list", "-o", "json"]);
    assert_eq!(
        json(&o)["runs"].as_array().map_or(0, |r| r.len()),
        0,
        "{}",
        stdout(&o)
    );
}

/// 11.1 review: `OPROBE_OUTPUT` is read in any case, as `-o` is.
#[test]
fn the_output_format_is_read_in_any_case() {
    let env = Env::new();
    for v in ["JSON", "Json"] {
        let o = env
            .cmd()
            .env("OPROBE_OUTPUT", v)
            .args(["show", "--list"])
            .output()
            .unwrap();
        assert_eq!(code(&o), 0, "{v}: {}", stderr(&o));
        assert!(json(&o)["runs"].is_array(), "{v}: {}", stdout(&o));
    }
    let o = env.run(&["show", "--list", "-o", "JSON"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
}

/// 11.1 review: an empty run reference names no run. It was a prefix of every id, and
/// `show --rm ""` deleted the only run.
#[test]
fn an_empty_run_reference_removes_nothing() {
    let env = Env::new();
    let o = env.run(&[
        "run",
        "memory://",
        "-d",
        "200ms",
        "--set",
        "warmup=0s",
        "-q",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    for empty in ["", " "] {
        let o = env.run(&["show", "--rm", empty, "-o", "json"]);
        assert_eq!(error_code(&o), "usage.unknown_run", "{}", stdout(&o));
    }
    let o = env.run(&["show", "--list", "-o", "json"]);
    assert_eq!(
        json(&o)["runs"].as_array().unwrap().len(),
        1,
        "{}",
        stdout(&o)
    );
}

/// 11.1 review: a damaged report `.json` is the user's file to fix (usage, exit 2), with the
/// hint a damaged run file gets, not an internal error.
#[test]
fn a_damaged_report_json_is_a_usage_error() {
    let env = Env::new();
    for (name, body) in [
        (
            "cut.json",
            b"{\"schema\": \"oprobe.report/11\", \"run\": {\"id\"".as_slice(),
        ),
        (
            "odd.json",
            b"{\"schema\": \"oprobe.report/11\", \"run\": 7}",
        ),
        // Bytes that are not UTF-8 (12.0: `internal`, exit 1).
        (
            "bytes.json",
            b"{\"schema\": \"oprobe.report/11\", \"run\": \"\xff\xfe\"}",
        ),
    ] {
        let f = env.path(name);
        std::fs::write(&f, body).unwrap();
        let o = env.run(&["show", f.to_str().unwrap(), "-o", "json"]);
        assert_eq!(code(&o), 2, "{name}: {}\n{}", stdout(&o), stderr(&o));
        assert_eq!(error_code(&o), "usage.invalid_argument", "{name}");
        let e = json(&o);
        assert!(
            e["error"]["hint"]
                .as_str()
                .unwrap_or("")
                .contains("copy it again"),
            "{name}: {e}"
        );
    }
}

/// 11.1 review: every operator of a comparison is checked, not just the first: the second
/// one's layer needs a 2 s warm-up the budget cannot hold.
#[test]
fn a_duration_budget_too_small_for_any_operator_is_refused_upfront() {
    let env = Env::new();
    let op = env.path("op.toml");
    std::fs::write(&op, "url = \"lab://clean\"\n\n[layers]\ntail_cut = true\n").unwrap();
    let o = env.run(&[
        "run",
        "lab://clean",
        op.to_str().unwrap(),
        "-d",
        "1s",
        "--set",
        "warmup=0s",
        "--max-duration",
        "2s",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o), 4, "{}\n{}", stdout(&o), stderr(&o));
    assert_eq!(error_code(&o), "safety.budget_exceeded");
    let o = env.run(&["show", "--list", "-o", "json"]);
    assert_eq!(
        json(&o)["runs"].as_array().map_or(0, |r| r.len()),
        0,
        "{}",
        stdout(&o)
    );
}

/// 10.0 P2.3: the loop has an end. A run of the operator a prove proved, on the same workload,
/// is checked against the proof: `verified` names the prove, its interval and what this run
/// observed against the prove's baseline run. Inside (or beyond) the interval it is verified
/// and suggests no prove of the same remedy; short of it, it says by how much.
#[test]
fn a_run_of_the_proven_operator_is_verified_against_the_proof() {
    let env = Env::new();
    let base = [
        "lab://throttle",
        "-d",
        "1s",
        "--set",
        "warmup=0s",
        "--set",
        "layers.retry.min_delay=20ms",
        "--set",
        "layers.retry.jitter=on",
    ];
    let mut args = vec!["run"];
    args.extend_from_slice(&base);
    args.extend_from_slice(&["-q", "-o", "json"]);
    let o = env.run(&args);
    assert!(matches!(code(&o), 0 | 3), "{}", stderr(&o));
    // A run with no proof behind it is not verified.
    assert!(
        json(&o)["runs"][0].get("verified").is_none(),
        "{}",
        stdout(&o)
    );
    let o = env.run(&[
        "prove",
        "last",
        "--with",
        "layers.concurrent_limit.http=8",
        "--objective",
        "p99",
        "-q",
        "-o",
        "json",
    ]);
    let p = json(&o);
    let verdict = p["verdict"].as_str().unwrap().to_owned();
    assert!(
        ["improved", "trade_off"].contains(&verdict.as_str()),
        "{p:#}"
    );
    let mut args = vec!["run"];
    args.extend_from_slice(&base);
    args.extend_from_slice(&[
        "--set",
        "layers.concurrent_limit.http=8",
        "-q",
        "-o",
        "json",
    ]);
    let o = env.run(&args);
    assert!(matches!(code(&o), 0 | 3), "{}", stderr(&o));
    let v = json(&o);
    validate("run", &v);
    let run = &v["runs"][0];
    let ver = &run["verified"];
    assert_eq!(ver["prove_id"], p["prove_id"], "{ver:#}");
    assert_eq!(ver["objective"], "p99", "{ver:#}");
    assert_eq!(ver["expected"], p["objective_delta"], "{ver:#}");
    let observed = ver["observed_ratio"].as_f64().unwrap();
    // The cap ends the throttling: the p99 falls by far, as the proof said.
    assert!(observed < -0.3, "{ver:#}");
    let held = ver["held"].as_str().unwrap();
    assert!(
        ["within", "beyond", "short", "unclear"].contains(&held),
        "{ver:#}"
    );
    // 10.0 P4: the verification is stored on the case of the run the prove changed, which
    // `show` and the list (the app's sidebar) both read.
    let baseline = p["run_id"].as_str().unwrap();
    let state = match held {
        "short" => "not_holding",
        // One run that cannot tell moves nothing: the change stays proved.
        "unclear" => "proved",
        _ => "verified",
    };
    let o = env.run(&["show", baseline, "-o", "json"]);
    let shown = json(&o);
    validate("show", &shown);
    assert_eq!(shown["case"]["state"], state, "{:#}", shown["case"]);
    assert_eq!(shown["case"]["verified"]["run_id"], run["run_id"]);
    assert_eq!(shown["case"]["prove_id"], p["prove_id"]);
    let o = env.run(&["show", "--list", "-o", "json"]);
    let listed = json(&o);
    let row = listed["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == baseline)
        .unwrap();
    assert_eq!(row["case"], state, "{row:#}");
    if state == "verified" {
        let nexts = v["next"].as_array().unwrap();
        assert!(
            nexts
                .iter()
                .all(|n| !n["cli"].as_str().unwrap().starts_with("oprobe prove")),
            "{v:#}"
        );
    }
}

/// 10.0 P2.1: `run --prove` is the whole loop in one command. The run, then the proof of its
/// top provable remedy: in JSON one document, the run set with the proof beside its runs.
#[test]
fn run_prove_profiles_then_proves_the_remedy() {
    let env = Env::new();
    let o = env.run(&[
        "run",
        "lab://throttle",
        "-d",
        "1s",
        "--set",
        "warmup=0s",
        "--set",
        "layers.retry.min_delay=20ms",
        "--set",
        "layers.retry.jitter=on",
        "--prove",
        "-q",
        "-o",
        "json",
    ]);
    assert!(matches!(code(&o), 0 | 3), "{}\n{}", stdout(&o), stderr(&o));
    let v = json(&o);
    validate("run", &v);
    let run_id = v["runs"][0]["run_id"].as_str().unwrap();
    let p = &v["prove"];
    assert_eq!(p["run_id"], run_id, "{p:#}");
    // The first step is the run's first finding whose `next` is a prove, a low-confidence lead
    // last (W1, 11.0); a limit keeps its rank, since every other number is measured under its
    // refusals (14.0; on a slow runner the throttling lab can read as `rate_limit`: macOS CI).
    let first = v["runs"][0]["brief"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| {
            f["next"]["cli"]
                .as_str()
                .is_some_and(|n| n.starts_with("oprobe prove"))
        })
        .min_by_key(|f| {
            f["confidence"] == "low" && f["code"] != "throttling" && f["code"] != "rate_limit"
        })
        .unwrap_or_else(|| panic!("{v:#}"));
    let step = &p["steps"][0];
    assert_eq!(step["finding"], first["code"], "{p:#}");
    assert!(p["verdict"].is_string(), "{p:#}");
    // For agents (10.0 P2.5): the lead sentence, the change typed as {path, value} (the value
    // is a number, not a string inside Rust or TOML), and each next step as argv.
    assert!(p["lead"].as_str().unwrap().len() > 10, "{p:#}");
    // The settings carry the changes of the result, each step's own remedy path among them when
    // it was kept.
    let settings = p["settings"].as_array().unwrap();
    let path = first["remedy"]["path"].as_str().unwrap();
    let set = settings
        .iter()
        .find(|s| s["path"] == path)
        .or_else(|| settings.first().filter(|_| step["outcome"] != "kept"))
        .unwrap_or_else(|| panic!("{path}: {p:#}"));
    // Typed: a number or a boolean is one, never a string; a word (`http.version = "h2"`, the
    // remedy of `cold_connections`) stays a string.
    assert!(!set["value"].is_null(), "{set}");
    if let Some(s) = set["value"].as_str() {
        assert!(
            s.parse::<f64>().is_err() && !["on", "off", "true", "false"].contains(&s),
            "{set}"
        );
    }
    for n in v["next"].as_array().unwrap() {
        let argv: Vec<&str> = n["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        assert_eq!(argv[0], "oprobe", "{n}");
        assert_eq!(
            argv.join(" "),
            n["cli"].as_str().unwrap().replace('\'', ""),
            "{n}"
        );
    }
    // The exit code is the proof's: the loop ends on its verdict.
    assert_eq!(code(&o) == 3, p["verdict"] == "worse", "{p:#}");

    // A clean run has nothing to prove: the run alone, and a warning that says so. Of 3 s: in
    // the 300 ms of `SMALL`, opening each worker's one connection took 13 % of the request time
    // on a Windows runner, a true `cold_connections` of so short a run.
    let mut args = run_args(&["lab://clean"], &["--prove", "-o", "json"]);
    let d = args.iter().position(|a| *a == "-d").unwrap();
    args[d + 1] = "3s";
    let o = env.run(&args);
    assert!(matches!(code(&o), 0 | 3), "{}", stderr(&o));
    let v = json(&o);
    validate("run", &v);
    assert!(v.get("prove").is_none(), "{v:#}");
    assert!(stderr(&o).contains("nothing to prove"), "{}", stderr(&o));

    // One operator only: the proof changes one run's operator.
    let o = env.run(&run_args(&["memory://", "lab://clean"], &["--prove"]));
    assert_eq!(code(&o), 2, "{}", stderr(&o));
    assert!(stderr(&o).contains("--prove"), "{}", stderr(&o));
}

/// 9.2: the A/B pairs run in a balanced order (9.1 drew each pair's order alone), the result
/// names the plan its sequential interval belongs to, and a trial that ended throttled is
/// followed by a cool-down before the next one (the uncapped baseline of `lab://throttle`
/// throttles in every trial).
#[test]
fn prove_balances_the_ab_order_and_cools_down_after_throttling() {
    let env = Env::new();
    // A quick retry keeps the throttled trials short (OpenDAL's default backs off for seconds).
    let o = env.run(&[
        "run",
        "lab://throttle",
        "-d",
        "1s",
        "--set",
        "warmup=0s",
        "--set",
        "layers.retry.min_delay=20ms",
        "--set",
        "layers.retry.jitter=on",
        "-q",
        "-o",
        "json",
    ]);
    assert!(matches!(code(&o), 0 | 3), "{}", stderr(&o));
    let o = env.run(&[
        "prove",
        "last",
        "--with",
        "layers.concurrent_limit.http=8",
        "--objective",
        "p99",
        "--trial",
        "300ms",
        "--pairs",
        "4",
        "-o",
        "json",
        "-q",
    ]);
    assert!(matches!(code(&o), 0 | 3), "{}\n{}", stdout(&o), stderr(&o));
    let v = json(&o);
    validate("prove", &v);
    assert_eq!(v["pairs_max_count"], 4, "{v:#}");
    let pairs = v["pairs_count"].as_u64().unwrap();
    assert!((3..=4).contains(&pairs), "{v:#}");
    // The first trial of each pair, in the order the trials ran.
    let mut first: Vec<Option<&str>> = vec![None; pairs as usize];
    for t in v["trials"].as_array().unwrap() {
        if let Some(p) = t["pair"].as_u64() {
            first[p as usize].get_or_insert(t["kind"].as_str().unwrap());
        }
    }
    for [a, b] in first.as_chunks::<2>().0 {
        assert_ne!(a, b, "one AB and one BA per block: {first:?}");
    }
    let notes: Vec<&str> = v["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap())
        .collect();
    assert!(
        notes
            .iter()
            .any(|n| n.contains("A/B order") && n.contains("balanced") && n.contains("sequential")),
        "{notes:?}"
    );
    let cooled: Vec<&&str> = notes.iter().filter(|n| n.contains("cooled down")).collect();
    assert_eq!(cooled.len(), 1, "said once: {notes:?}");
    assert!(cooled[0].contains("ended throttled"), "{notes:?}");
    // The verdict is the interval: it never says more than the interval does.
    let d = &v["objective_delta"];
    let excludes = d["low"].as_f64().unwrap() > 0.0 || d["high"].as_f64().unwrap() < 0.0;
    assert!(v["verdict"] == "inconclusive" || excludes, "{v:#}");
}

#[test]
fn prove_judges_a_change_and_hides_its_trials() {
    let env = Env::new();
    let o = env.run(&[
        "run",
        "lab://demo",
        "-d",
        "1s",
        "--set",
        "warmup=0s",
        "--preset",
        "small-files",
        "-q",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let run_id = json(&o)["runs"][0]["run_id"].as_str().unwrap().to_owned();
    let o = env.run(&[
        "prove",
        "last",
        "--with",
        "read.gap=1MiB",
        "--trial",
        "300ms",
        "--pairs",
        "3",
        "-o",
        "json",
        "-q",
    ]);
    assert!(matches!(code(&o), 0 | 3), "{}\n{}", stdout(&o), stderr(&o));
    let v = json(&o);
    validate("prove", &v);
    assert!(
        ["improved", "trade_off", "worse", "inconclusive"]
            .contains(&v["verdict"].as_str().unwrap())
    );
    assert_eq!(v["run_id"], run_id.as_str());
    assert_eq!(v["change"][0], "read.gap=1MiB");
    assert!(v["diff"]["toml"].as_str().unwrap().contains("gap"), "{v}");
    // K4-2: the whole changed operator as Rust that pastes, beside the diff lines.
    let rust = v["diff"]["operator_rust"].as_str().unwrap();
    assert!(rust.contains("fn build_operator()"), "{rust}");
    assert!(rust.contains(".gap(") && !rust.starts_with('+'), "{rust}");
    assert_eq!(v["pairs_count"], 3);
    let d = &v["objective_delta"];
    assert!(d["low"].as_f64().unwrap() > -1.0, "never below -100 %: {d}");
    assert!(d["low"].as_f64().unwrap() <= d["high"].as_f64().unwrap());
    let trials = v["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 6);
    // The trials are children of the prove: hidden from the list, and `last` is still the
    // run the user made (U4).
    let o = env.run(&["show", "--list", "-o", "json"]);
    let list = json(&o);
    validate("run-list", &list);
    assert_eq!(list["total_count"], 1);
    // With those measured again because this machine paused in them, as the prove says.
    let again = v["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str())
        .find(|n| n.contains("measured again because the client itself stood still"))
        .map_or(0, |n| n.split(' ').next().unwrap().parse::<u64>().unwrap());
    assert_eq!(list["hidden_trials_count"], 6 + again, "{:#}", v["notes"]);
    assert_eq!(list["proves"][0]["prove_id"], v["prove_id"]);
    let all = json(&env.run(&["show", "--list", "--all", "-o", "json"]));
    assert_eq!(all["total_count"], 7 + again);
    let trial = json(&env.run(&["show", trials[0]["run_id"].as_str().unwrap(), "-o", "json"]));
    assert_eq!(trial["report"]["run"]["parent_id"], v["prove_id"]);
    let last = json(&env.run(&["show", "last", "-o", "json"]));
    assert_eq!(last["report"]["run"]["id"], run_id.as_str(), "{last:#}");
    // Removing the prove removes its trials.
    let o = env.run(&[
        "show",
        "--rm",
        v["prove_id"].as_str().unwrap(),
        "-o",
        "json",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_eq!(env.runs().len(), 1);
    // A finding the run does not have; a dry run plans and sends nothing.
    let o = env.run(&["prove", "last", "hung_requests", "-o", "json"]);
    assert_eq!(code(&o), 2, "{}", stdout(&o));
    assert_eq!(error_code(&o), "usage.invalid_argument");
    let o = env.run(&[
        "prove",
        "last",
        "--with",
        "read.gap=1MiB",
        "--dry-run",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(
        json(&o)["plan"]["estimated_requests_count"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(env.runs().len(), 1);
}

/// A budget breach in the middle of a prove (`--max-requests`) stops the trials, keeps exit 4
/// and prints and saves the partial result, so the trials stay attached to the prove.
#[test]
fn a_budget_breach_keeps_the_partial_prove() {
    let env = Env::new();
    let o = env.run(&run_args(&["lab://clean"], &["-q", "-o", "json"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let prove = |max_requests: &str| {
        env.run(&[
            "prove",
            "last",
            "--with",
            "read.gap=1MiB",
            "--trial",
            "300ms",
            "--pairs",
            "3",
            "--max-requests",
            max_requests,
            "-o",
            "json",
        ])
    };
    // How many requests a trial makes, then a budget that breaks in the third trial.
    let o = prove("100000000");
    assert!(matches!(code(&o), 0 | 3), "{}", stderr(&o));
    let full = json(&o);
    let per_trial = full["trials"][0]["requests_count"].as_u64().unwrap();
    let o = env.run(&["show", "--rm", full["prove_id"].as_str().unwrap()]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    for max in [per_trial * 5 / 2, 10] {
        let o = prove(&max.to_string());
        assert_eq!(code(&o), 4, "{}\n{}", stdout(&o), stderr(&o));
        let v = json(&o);
        validate("prove", &v);
        assert_eq!(v["budget_exceeded"], true, "{v}");
        // Stopped before the three pairs asked for. Where it stops varies: a 300 ms trial
        // made 398 to 600 requests on one CI runner, so 2.5 trials' worth can hold four.
        assert!(v["pairs_count"].as_u64().unwrap() < 3, "{v}");
        assert_eq!(v["verdict"], "inconclusive", "{v}");
        assert!(
            v["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n.as_str().unwrap().contains("a budget stopped the prove")),
            "{v}"
        );
        let id = v["prove_id"].as_str().unwrap();
        assert!(
            env.data()
                .join("runs")
                .join(format!("{id}.prove.json"))
                .is_file(),
            "the partial prove is saved"
        );
        assert!(env.runs().len() > 1, "the trial runs are saved");
        // No trial is orphaned: removing the prove removes them all.
        let o = env.run(&["show", "--rm", id]);
        assert_eq!(code(&o), 0, "{}", stderr(&o));
        assert_eq!(env.runs().len(), 1, "max {max}");
    }
}

/// A budget that allows fewer than three A/B pairs cannot decide: the verdict is
/// `inconclusive` (exit 0), with a note, however large the measured difference.
#[test]
fn prove_needs_three_pairs_to_decide() {
    let env = Env::new();
    let o = env.run(&run_args(&["lab://clean"], &["-q", "-o", "json"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    // Whatever one or two pairs measure, they cannot decide. A trial is 500 ms of window and
    // 100 ms of warm-up: three pairs take at least 3.6 s and never fit in 3 s. One pair fits
    // while a trial takes up to 1.5 s. A machine slower than that (a Linux CI runner was) ends
    // the proof before its first pair, with the budget's exit code: that decides nothing
    // either, and is accepted here, since 9.3 no longer starts the second half of a pair past
    // the budget.
    let o = env.run(&[
        "prove",
        "last",
        "--with",
        "layers.retry.min_delay=10ms",
        "--trial",
        "500ms",
        "--max-duration",
        "3s",
        "-o",
        "json",
    ]);
    let v = json(&o);
    validate("prove", &v);
    let pairs = v["pairs_count"].as_u64().unwrap();
    assert!(pairs <= 2, "{v}");
    assert_eq!(v["verdict"], "inconclusive", "{v}");
    let want = if pairs == 0 { 4 } else { 0 };
    assert_eq!(code(&o), want, "{}\n{}", stdout(&o), stderr(&o));
    assert!(
        v["notes"].as_array().unwrap().iter().any(|n| n
            .as_str()
            .unwrap()
            .contains(&format!("allowed only {pairs} pair"))),
        "{v}"
    );
    // `--pairs` below three is refused.
    let o = env.run(&["prove", "last", "--with", "read.gap=1MiB", "--pairs", "2"]);
    assert_eq!(code(&o), 2, "{}", stderr(&o));
    // And above twelve, the most the sequential test is calibrated for (9.2 ran `--pairs 13`
    // as 12 without a word).
    let o = env.run(&["prove", "last", "--with", "read.gap=1MiB", "--pairs", "13"]);
    assert_eq!(code(&o), 2, "{}", stderr(&o));
    assert!(stderr(&o).contains("at most 12"), "{}", stderr(&o));
    // The flag the docs cite is in the help, with its range.
    let help = stdout(&env.run(&["prove", "--help"]));
    assert!(
        help.contains("--pairs <N>") && help.contains("3 to 12"),
        "{help}"
    );
    assert!(help.contains("--trial <DURATION>"), "{help}");
}

/// `--with` (and `--set`) pairs apply as one change, in any order: a layer switched on with its
/// field, as the app sends its edits.
#[test]
fn with_and_set_pairs_apply_in_any_order() {
    let env = Env::new();
    let o = env.run(&run_args(&["memory://"], &["-q", "-o", "json"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    for with in [
        // `memory` has no HTTP client: its limit is on operations (W10).
        [
            "layers.concurrent_limit=on",
            "layers.concurrent_limit.operations=24",
        ],
        [
            "layers.concurrent_limit.operations=24",
            "layers.concurrent_limit=on",
        ],
    ] {
        let o = env.run(&[
            "prove",
            "last",
            "--with",
            with[0],
            "--with",
            with[1],
            "--dry-run",
            "-o",
            "json",
        ]);
        assert_eq!(code(&o), 0, "{with:?}: {}\n{}", stdout(&o), stderr(&o));
        let o = env.run(&run_args(
            &["memory://"],
            &[
                "--set",
                with[0],
                "--set",
                with[1],
                "--dry-run",
                "-o",
                "json",
            ],
        ));
        assert_eq!(code(&o), 0, "{with:?}: {}\n{}", stdout(&o), stderr(&o));
    }
    // A limit layer without a limit is still refused.
    let o = env.run(&[
        "prove",
        "last",
        "--with",
        "layers.concurrent_limit=on",
        "--dry-run",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o), 2, "{}", stdout(&o));
    assert!(stdout(&o).contains("needs `http`"), "{}", stdout(&o));
}

/// Every file under `dir`, recursively, as text (`.oprobe` run files decompressed too).
fn files_text(dir: &std::path::Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let raw = std::fs::read(&p).unwrap();
            let mut text = String::from_utf8_lossy(&raw).into_owned();
            // Run files are zstd segments: read every frame that decodes.
            if let Ok(mut dec) = zstd::stream::read::Decoder::new(&raw[..]) {
                let mut buf = Vec::new();
                let _ = std::io::Read::read_to_end(&mut dec, &mut buf);
                text.push_str(&String::from_utf8_lossy(&buf));
            }
            out.push((p, text));
        }
    }
    out
}

/// A secret given with `--with` or in `op.toml` never shows in what prove prints (the plan,
/// the diff, the next command) or stores (`<id>.prove.json`, the trial runs).
#[test]
fn prove_never_prints_or_stores_secrets() {
    let env = Env::new();
    let op = env.path("op.toml");
    std::fs::write(
        &op,
        "url = \"lab://clean\"\n[options]\nsecret_access_key = \"SEKRIT2\"\n",
    )
    .unwrap();
    let op = op.to_str().unwrap();
    let mut outputs = Vec::new();
    let o = env.run(&run_args(&[op], &["-q", "-o", "json"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    outputs.push(o);
    let with = [
        "--with",
        "options.secret_access_key=SEKRIT1",
        "--with",
        "read.gap=1MiB",
    ];
    for extra in [
        &["--dry-run"][..],
        &["--dry-run", "-o", "json"],
        &["--trial", "300ms", "--pairs", "3"],
        &["--trial", "300ms", "--pairs", "3", "-o", "json"],
    ] {
        let mut args = vec!["prove", "last"];
        args.extend_from_slice(&with);
        args.extend_from_slice(extra);
        let o = env.run(&args);
        assert!(matches!(code(&o), 0 | 3), "{args:?}: {}", stderr(&o));
        outputs.push(o);
    }
    // The change is still shown, redacted, and the next command reads it from the
    // environment.
    let v = json(outputs.last().unwrap());
    assert!(
        v["change"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "options.secret_access_key=<redacted>"),
        "{v}"
    );
    // 9.7: an unproven change has no profile step in `next`; its run command keeps the
    // secret as an environment variable all the same.
    let next = v["run_command"].to_string();
    assert!(next.contains("${SECRET_ACCESS_KEY}"), "{next}");
    for o in &outputs {
        for secret in ["SEKRIT1", "SEKRIT2"] {
            assert!(
                !stdout(o).contains(secret),
                "{secret} on stdout: {}",
                stdout(o)
            );
            assert!(
                !stderr(o).contains(secret),
                "{secret} on stderr: {}",
                stderr(o)
            );
        }
    }
    let files = files_text(&env.data());
    assert!(
        files
            .iter()
            .any(|(p, _)| p.to_string_lossy().ends_with(".prove.json"))
    );
    for (p, text) in files {
        for secret in ["SEKRIT1", "SEKRIT2"] {
            assert!(!text.contains(secret), "{secret} in {}", p.display());
        }
    }
}

/// One prove budget: `--max-duration` bounds the whole proof, and the dry run estimates the
/// whole proof.
#[test]
fn prove_has_one_budget_and_estimates_the_whole_proof() {
    let env = Env::new();
    let h = stdout(&env.run(&["prove", "--help"]));
    assert!(h.contains("--max-duration"), "{h}");
    assert!(!h.contains("--budget"), "{h}");
    let o = env.run(&run_args(&["lab://clean"], &["-q", "-o", "json"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let o = env.run(&[
        "prove",
        "last",
        "--with",
        "read.gap=1MiB",
        "--max-duration",
        "90s",
        "--dry-run",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    validate("prove-plan", &json(&o));
    let p = &json(&o)["proof"];
    assert_eq!(p["budget_s"], 90.0, "{p}");
    assert_eq!(p["pairs_min_count"], 3, "{p}");
    assert_eq!(p["trials_max_count"], 24, "{p}");
    let (lo, hi) = (
        p["eta_min_s"].as_f64().unwrap(),
        p["eta_max_s"].as_f64().unwrap(),
    );
    assert!(lo > 0.0 && lo <= hi && hi <= 90.0, "{p}");
    // Six trials at least: the estimate is the proof's, not one trial's.
    assert!(lo >= 6.0 * p["trial_eta_s"].as_f64().unwrap() - 1e-6, "{p}");
    assert!(
        p["command"]
            .as_str()
            .unwrap()
            .ends_with("--with read.gap=1MiB --max-duration 90s"),
        "{p}"
    );
    let o = env.run(&["prove", "last", "--with", "read.gap=1MiB", "--dry-run"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let t = stdout(&o);
    assert!(t.contains("6–24 trials") && t.contains("ETA"), "{t}");
    assert!(!t.contains("--warmup"), "{t}");
    assert_eq!(env.runs().len(), 1, "a dry run runs nothing");
}

/// 5.x vestiges are gone from the surface: `--set sla…` is an unknown key (10), the run list has no
/// label column and names verdicts OK / Review / Attention / Critical, and `lab` lists the
/// app's six scenarios.
#[test]
fn five_x_vestiges_are_gone() {
    let env = Env::new();
    for bad in ["sla=none", "p99_ms=50"] {
        let o = env.run(&["run", "memory://", "--set", bad, "-o", "json"]);
        assert_eq!(code(&o), 2, "{bad}: {}", stdout(&o));
        let v = json(&o);
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .contains("unknown --set key"),
            "{v}"
        );
    }
    let o = env.run(&run_args(&["memory://"], &["-q"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let list = stdout(&env.run(&["show", "--list", "--color", "never"]));
    assert!(!list.contains("label"), "{list}");
    assert!(
        ["OK", "Review", "Attention", "Critical"]
            .iter()
            .any(|l| list.contains(l)),
        "{list}"
    );
    let show = stdout(&env.run(&["show", "last", "--color", "never"]));
    assert!(!show.contains("sla"), "{show}");
    let o = env.run(&["lab", "bogus"]);
    assert_eq!(code(&o), 2);
    assert!(
        stderr(&o).contains("demo, throttle, stragglers, lossy, flaky, parquet, ratelimit"),
        "{}",
        stderr(&o)
    );
    // Every scenario is listed (11.0; 10.x hid twelve of them).
    let h = stdout(&env.run(&["lab", "--help"]));
    assert!(h.contains("hotkey") && h.contains("listing"), "{h}");
}

/// `lab --max-store-size` is hidden from the help (design 9.1 §3), and still taken.
#[test]
fn lab_max_store_size_is_hidden_but_accepted() {
    let env = Env::new();
    let h = stdout(&env.run(&["lab", "--help"]));
    assert!(!h.contains("--max-store-size"), "{h}");
    assert!(h.contains("--allow-remote"), "{h}");
    // A zero size is refused by its parser, not as an unknown flag.
    let o = env.run(&["lab", "--max-store-size", "0"]);
    assert_eq!(code(&o), 2);
    let e = stderr(&o);
    assert!(!e.contains("unexpected argument"), "{e}");
    assert!(e.contains("max-store-size"), "{e}");
}

#[test]
fn bare_oprobe_is_the_app() {
    let env = Env::new();
    let o = env.run(&[]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(stdout(&o).contains("app"), "{}", stdout(&o));
    let o = env.run(&["-o", "json"]);
    assert_eq!(code(&o), 2);
    validate("error", &json(&o));
}

/// A double click on a run file runs `oprobe PATH` (6.3.0: `unrecognized subcommand`). When the
/// only argument is an existing `.oprobe` or `.json` file, it is the bare app opening it; off a
/// desktop and a terminal, the help says how to read it here.
#[test]
fn a_run_file_alone_opens_the_app() {
    let env = Env::new();
    let o = env.run(&run_args(&["memory://"], &["-q"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let oprobe = env.runs().pop().unwrap();
    let report = env.path("report.JSON");
    std::fs::write(&report, stdout(&env.run(&["show", "last", "-o", "json"]))).unwrap();
    // Exactly as a file manager starts it: the path alone.
    let alone = |path: &std::path::Path| {
        Command::new(env!("CARGO_BIN_EXE_oprobe"))
            .env("OPROBE_DATA_DIR", env.data())
            .env("OPROBE_CONFIG", env.path("config.toml"))
            .env_remove("OPROBE_OUTPUT")
            .arg(path)
            .output()
            .unwrap()
    };
    for file in [&oprobe, &report] {
        let o = alone(file);
        assert_eq!(code(&o), 0, "{}{}", stdout(&o), stderr(&o));
        let t = stdout(&o);
        assert!(t.contains("the app"), "{t}");
        // The path is quoted for the shell where it needs it (Windows paths always do).
        let name = file.file_name().unwrap().to_string_lossy();
        assert!(
            t.lines()
                .any(|l| l.contains("oprobe show ") && l.contains(name.as_ref())),
            "{t}"
        );
    }
    // Anything else is still a command line: a missing file, another extension, more arguments.
    let toml = env.path("op.toml");
    std::fs::write(&toml, "url = \"memory://\"\n").unwrap();
    for path in [env.path("missing.oprobe"), toml] {
        let o = alone(&path);
        assert_eq!(code(&o), 2, "{}", stdout(&o));
    }
    let o = env.run(&[oprobe.to_str().unwrap()]);
    assert_eq!(code(&o), 2, "{}", stdout(&o));
}

#[test]
fn help_names_the_four_commands() {
    let env = Env::new();
    let h = stdout(&env.run(&["--help"]));
    for c in ["run", "prove", "show", "lab", "demo"] {
        assert!(h.contains(&format!("  {c}")), "{c}: {h}");
    }
    for gone in ["mcp", "tune", "compare", "doctor", "target", "watch"] {
        assert!(!h.contains(&format!("\n  {gone} ")), "{gone}: {h}");
    }
}

#[test]
fn a_closed_stdout_ends_quietly() {
    let env = Env::new();
    let _ = env.run(&run_args(&["memory://"], &["-q"]));
    let mut child = env
        .cmd()
        .args(["show", "last", "--detail"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    assert!(!stderr(&out).contains("panicked"), "{}", stderr(&out));
}

/// `run A B` runs one workload for every operator (K2): the first operator's, not each lab's
/// own defaults (7.0: its workers on `lab://demo`, 16 on `lab://ratelimit`). The budgets cover
/// what all the operators spend together.
#[test]
fn several_operators_share_one_workload_and_one_budget() {
    let env = Env::new();
    let o = env.run(&[
        "run",
        "lab://demo",
        "lab://ratelimit",
        "--dry-run",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v = json(&o);
    validate("plan", &v);
    let p = v["plans"].as_array().unwrap();
    assert_eq!(
        p[0]["concurrency_count"], p[1]["concurrency_count"],
        "{v:#}"
    );
    assert_eq!(p[0]["preset"], p[1]["preset"]);
    assert_eq!(p[0]["duration_s"], p[1]["duration_s"]);
    // One operator's plan fits the budget; the two together do not.
    let one = json(&env.run(&run_args(&["memory://"], &["--dry-run", "-o", "json"])));
    let n = one["plans"][0]["estimated_requests_count"]
        .as_u64()
        .unwrap();
    let budget = (n * 3 / 2).to_string();
    let o = env.run(&run_args(
        &["memory://", "memory://"],
        &["--dry-run", "--max-requests", &budget, "-o", "json"],
    ));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v = json(&o);
    let w = v["warnings"].to_string();
    assert!(
        w.contains("2 operators together") && w.contains("--max-requests"),
        "{v:#}"
    );
}

/// A spent budget prints what it let finish, like Ctrl-C does (K10): the brief on stdout and
/// the error on stderr; under `-o json`, the runs with the error. Still exit 4, and the
/// operators after it do not run.
#[test]
fn a_budget_stop_prints_the_runs_it_let_finish() {
    let env = Env::new();
    let args = [
        "run",
        "memory://",
        "memory://",
        "-d",
        "5s",
        "--set",
        "warmup=0s",
        // Enough for the first operator's dataset upload (about 260 requests) and a window.
        "--max-requests",
        "400",
    ];
    let o = env.run(&args);
    assert_eq!(code(&o), 4, "{}", stderr(&o));
    assert!(stdout(&o).contains("ops/s"), "the brief: {}", stdout(&o));
    assert!(
        stderr(&o).contains("error:") && stderr(&o).contains("request budget"),
        "{}",
        stderr(&o)
    );
    let mut a = args.to_vec();
    a.extend(["-o", "json"]);
    let o = env.run(&a);
    assert_eq!(code(&o), 4, "{}", stderr(&o));
    let v = json(&o);
    validate("run", &v);
    assert_eq!(error_code(&o), "safety.budget_exceeded");
    let runs = v["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "the second operator does not run: {v:#}");
    assert!(runs[0]["brief"]["partial"].is_object(), "{v:#}");
}

/// `show PROVE_ID` shows the stored result as `prove` printed it (K11), also once its run is
/// removed; `show --list` limits the proves with `-n` and says so (K7).
#[test]
fn show_opens_a_prove_and_lists_proves_within_the_limit() {
    let env = Env::new();
    let o = env.run(&run_args(&["lab://clean"], &["-q", "-o", "json"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let run_id = json(&o)["runs"][0]["run_id"].as_str().unwrap().to_owned();
    let prove = || {
        let o = env.run(&[
            "prove",
            "last",
            "--with",
            "read.gap=1MiB",
            "--trial",
            "300ms",
            // Three pairs, and room for a machine that takes a second over each trial: under
            // `--max-duration 2500ms` a slow first trial left no time for its pair (exit 4).
            "--pairs",
            "3",
            "--max-duration",
            "10s",
            "-o",
            "json",
        ]);
        assert!(matches!(code(&o), 0 | 3), "{}", stderr(&o));
        json(&o)
    };
    let first = prove();
    let second = prove();
    let id = first["prove_id"].as_str().unwrap();
    // The list: one of each with -n 1, and it says how many proves there are.
    let o = env.run(&["show", "--list", "-n", "1", "-o", "json"]);
    let list = json(&o);
    validate("run-list", &list);
    assert_eq!(list["proves"].as_array().unwrap().len(), 1, "{list:#}");
    assert_eq!(list["proves_total_count"], 2);
    assert_eq!(list["proves"][0]["prove_id"], second["prove_id"]);
    let t = stdout(&env.run(&["show", "--list", "-n", "1"]));
    assert!(t.contains("1 of 2 proves"), "{t}");
    // The prove itself: the prove schema, the same text as `prove`, exit 0.
    let o = env.run(&["show", id, "-o", "json"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v = json(&o);
    validate("prove", &v);
    assert_eq!(v["prove_id"], first["prove_id"]);
    assert_eq!(v["change"], first["change"]);
    let t = stdout(&env.run(&["show", id]));
    assert!(t.contains(" on goodput"), "{t}");
    // Its run removed: the prove still shows.
    let o = env.run(&["show", "--rm", &run_id]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let o = env.run(&["show", id, "-o", "json"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    validate("prove", &json(&o));
}

/// `show` refuses what it cannot show, naming the right flag: `--by` on a file without
/// request rows (K9), `--since` past the window (K12: 7.0 blamed an `--until` nobody passed).
#[test]
fn show_refuses_a_range_or_grouping_it_cannot_show() {
    let env = Env::new();
    let o = env.run(&run_args(&["memory://"], &["-q"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let o = env.run(&["show", "last", "--since", "100s", "-o", "json"]);
    assert_eq!(code(&o), 2, "{}", stdout(&o));
    let e = json(&o);
    let msg = e["error"]["message"].as_str().unwrap();
    assert!(msg.contains("--since") && msg.contains("window"), "{e:#}");
    assert!(!msg.contains("--until"), "{e:#}");
    // A report `.json` has no request rows: --by is refused like --since.
    let report = json(&env.run(&["show", "last", "-o", "json"]))["report"].clone();
    let file = env.path("report.json");
    std::fs::write(&file, serde_json::to_vec(&report).unwrap()).unwrap();
    let f = file.to_str().unwrap();
    for by in ["api", "conn", "stage"] {
        let o = env.run(&["show", f, "--by", by, "-o", "json"]);
        assert_eq!(code(&o), 2, "{by}: {}", stdout(&o));
        assert_eq!(error_code(&o), "usage.invalid_argument");
        let e = json(&o);
        assert!(
            e["error"]["message"]
                .as_str()
                .unwrap()
                .contains("request rows"),
            "{e:#}"
        );
    }
}

/// A zero duration is refused with a classified usage error (K13): a 0 s window measures
/// nothing, a 0 s budget stops at once, a 0 s trial proves nothing.
#[test]
fn zero_durations_are_refused() {
    let env = Env::new();
    for args in [
        vec!["run", "memory://", "-d", "0s"],
        vec!["run", "memory://", "-d", "0"],
        vec!["run", "memory://", "--max-duration", "0s"],
        vec!["prove", "last", "--trial", "0s"],
        vec!["prove", "last", "--max-duration", "0s"],
        vec!["run", "memory://", "-d", "-1s"],
    ] {
        let mut a = args.clone();
        a.extend(["-o", "json"]);
        let o = env.run(&a);
        assert_eq!(code(&o), 2, "{args:?}: {}", stdout(&o));
        assert_eq!(error_code(&o), "usage.invalid_argument", "{args:?}");
        validate("error", &json(&o));
    }
    assert!(env.runs().is_empty());
}

/// Requests that lost their connection (`lab://flaky` resets) are counted in the remotes and
/// `--by conn` tables under a `no connection` row, not dropped or filed under connection 0.
#[test]
fn reset_requests_show_under_no_connection() {
    let env = Env::new();
    let o = env.run(&[
        "run",
        "lab://flaky",
        "-d",
        "1s",
        "--set",
        "warmup=0s",
        "-q",
        "-o",
        "json",
        "--detail",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let r = json(&o)["runs"][0]["report"].clone();
    let resets = r["resilience"]["network_errors_count"].as_u64().unwrap();
    assert!(resets > 0, "{}", r["resilience"]);
    let remotes = r["network"]["remotes"].as_array().unwrap();
    let none = remotes
        .iter()
        .find(|x| x["remote"] == "no connection")
        .unwrap_or_else(|| panic!("{remotes:#?}"));
    assert_eq!(none["requests_count"], resets);
    let total: u64 = remotes
        .iter()
        .map(|x| x["requests_count"].as_u64().unwrap())
        .sum();
    assert_eq!(total, r["connections"]["requests_count"].as_u64().unwrap());
    let by = json(&env.run(&["show", "last", "--by", "conn", "-o", "json"]));
    validate("show", &by);
    let groups = by["by"]["groups"].as_array().unwrap();
    assert!(!groups.iter().any(|g| g["key"] == "0"), "{groups:#?}");
    let g = groups
        .iter()
        .find(|g| g["key"] == "no connection")
        .unwrap_or_else(|| panic!("{groups:#?}"));
    assert_eq!(g["requests_count"], resets);
}

#[test]
fn show_compares_multiple_runs_and_prove_saves_when_improved() {
    let env = Env::new();
    let o1 = env.run(&run_args(&["lab://clean"], &["-q", "-o", "json"]));
    assert_eq!(code(&o1), 0, "{}", stderr(&o1));
    let id1 = json(&o1)["runs"][0]["run_id"].as_str().unwrap().to_owned();

    let o2 = env.run(&run_args(
        &["lab://clean"],
        &["--set", "layers.retry.jitter=on", "-q", "-o", "json"],
    ));
    assert_eq!(code(&o2), 0, "{}", stderr(&o2));
    let id2 = json(&o2)["runs"][0]["run_id"].as_str().unwrap().to_owned();

    // `show A B -o json` is a `schemas/run.json` document with a side-by-side comparison.
    let cmp = env.run(&["show", &id1, &id2, "-o", "json"]);
    assert_eq!(code(&cmp), 0, "{}", stderr(&cmp));
    let v = json(&cmp);
    validate("run", &v);
    assert_eq!(v["runs"].as_array().unwrap().len(), 2);
    assert!(v["comparison"].is_object(), "{v:#}");

    // `show A B --detail` renders both runs and the per-API comparison table in text.
    let text = stdout(&env.run(&["show", &id1, &id2, "--detail"]));
    assert!(text.contains(&id1) && text.contains(&id2), "{text}");
    assert!(text.contains("GetObject"), "{text}");

    // `prove --save` on an improved remedy writes `op.toml`, and `show last-prove` opens it.
    // Deterministic: one operation at a time against 20 ms of latency, then sixteen (about
    // 16× the goodput, whatever the machine).
    let o_lim = env.run(&[
        "run",
        "lab://lossy",
        // Small objects: the lab's default workload reads 4 MiB ones at 4 MiB/s.
        "--objects",
        "64",
        "--object-size",
        "16KiB",
        "-c",
        "16",
        "-d",
        "800ms",
        "--set",
        "warmup=0s",
        "--set",
        "layers.concurrent_limit.operations=1",
        "-q",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o_lim), 0, "{}", stderr(&o_lim));
    let save_path = env.path("proven-op.toml");
    let p = env.run(&[
        "prove",
        "last",
        "--with",
        "layers.concurrent_limit.operations=64",
        "--trial",
        "400ms",
        "--pairs",
        "3",
        "--save",
        save_path.to_str().unwrap(),
        "-q",
        "-o",
        "json",
    ]);
    assert_eq!(code(&p), 0, "{}", stderr(&p));
    let pv = json(&p);
    validate("prove", &pv);
    assert_eq!(pv["verdict"], "improved", "{pv:#}");
    let saved = std::fs::read_to_string(&save_path).unwrap();
    assert!(saved.contains("operations = 64"), "{saved}");
    assert_eq!(pv["saved_to"].as_str(), save_path.to_str());
    // W7: the next profile replays the run's workload on the proven operator, saved: the file
    // holds the change, and nothing repeats or undoes it (9.8: it came again as `--set`).
    let next = pv["run_command"].as_str().unwrap();
    assert!(
        next.starts_with(&format!(
            "oprobe run {}",
            oprobe_core::model::spec::shell_quote(&save_path.display().to_string())
        )),
        "{next}"
    );
    assert!(
        !next.contains("layers.concurrent_limit.operations"),
        "{next}"
    );
    assert!(
        next.starts_with("oprobe run ") && next.contains("-c 16") && next.contains("-d 800ms"),
        "{next}"
    );
    let stored: Value = serde_json::from_slice(
        &std::fs::read(env.data().join(format!(
            "runs/{}.prove.json",
            pv["prove_id"].as_str().unwrap()
        )))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(stored["saved_to"], pv["saved_to"]);
    // Its result saves the change once more, elsewhere, and no trial runs for it (18.4).
    let count = || std::fs::read_dir(env.data().join("runs")).unwrap().count();
    let (runs, again) = (count(), env.path("again-op.toml"));
    let id = pv["prove_id"].as_str().unwrap();
    let from_result = |args: &[&str]| {
        let o = env.run(&[&["prove", id], args, &["-q", "-o", "json"]].concat());
        assert_eq!(count(), runs, "a trial ran");
        o
    };
    let s = from_result(&["--save", again.to_str().unwrap()]);
    assert_eq!(code(&s), 0, "{}", stderr(&s));
    let sv = json(&s);
    validate("prove", &sv);
    assert_eq!(sv["saved_to"].as_str(), again.to_str());
    assert_eq!(std::fs::read_to_string(&again).unwrap(), saved);
    assert_eq!(sv["trials"], pv["trials"]);
    for args in [&[][..], &["throttling", "--save", "x.toml"][..]] {
        let o = from_result(args);
        assert_eq!(code(&o), 2, "{}", stdout(&o));
        assert_eq!(error_code(&o), "usage.invalid_argument");
    }
    // Verify (9.10): a run of the saved operator, compared with the run it was proved on,
    // says what the prove expected and what this run observed.
    let lim_id = json(&o_lim)["runs"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let o_saved = env.run(&[
        "run",
        save_path.to_str().unwrap(),
        "-c",
        "16",
        "-d",
        "800ms",
        "--set",
        "warmup=0s",
        "-q",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o_saved), 0, "{}", stderr(&o_saved));
    let saved_id = json(&o_saved)["runs"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cmp = env.run(&["show", &lim_id, &saved_id, "-o", "json"]);
    let v = json(&cmp);
    validate("run", &v);
    let diffs = v["comparison"]["differences"].to_string();
    assert!(
        diffs.contains(&format!(
            "prove {} expected goodput",
            pv["prove_id"].as_str().unwrap()
        )) && diffs.contains("this run observed"),
        "{v:#}"
    );
    // In the other order too: the app's sidebar lists the newer run first (9.11 B1).
    let v = json(&env.run(&["show", &saved_id, &lim_id, "-o", "json"]));
    let diffs = v["comparison"]["differences"].to_string();
    assert!(
        diffs.contains(&format!(
            "prove {} expected goodput",
            pv["prove_id"].as_str().unwrap()
        )),
        "{v:#}"
    );
    // Not improved (sixteen workers down to one operation at a time): nothing is written.
    let o_free = env.run(&[
        "run",
        "lab://lossy",
        // Small objects: the lab's default workload reads 4 MiB ones at 4 MiB/s.
        "--objects",
        "64",
        "--object-size",
        "16KiB",
        "-c",
        "16",
        "-d",
        "800ms",
        "--set",
        "warmup=0s",
        "-q",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o_free), 0, "{}", stderr(&o_free));
    let not_saved = env.path("not-saved-op.toml");
    let p_worse = env.run(&[
        "prove",
        "last",
        "--with",
        "layers.concurrent_limit.operations=1",
        "--trial",
        "400ms",
        // Up to 8 (9.9 R2): the sequential test stops once it decides, and 3 pairs of a lossy
        // service left macOS CI undecided (−96 %..+39 %).
        "--pairs",
        "8",
        "--save",
        not_saved.to_str().unwrap(),
        "-q",
        "-o",
        "json",
    ]);
    let wv = json(&p_worse);
    validate("prove", &wv);
    assert_eq!(wv["verdict"], "worse", "{wv:#}");
    assert_eq!(code(&p_worse), 3, "{}", stderr(&p_worse));
    assert!(!not_saved.exists(), "a worse change was saved");
    assert!(wv.get("saved_to").is_none(), "{wv:#}");
    assert!(
        wv["notes"]
            .to_string()
            .contains("skipped: verdict is worse"),
        "{wv:#}"
    );
    let o = env.run(&["prove", "last-prove", "--save", not_saved.to_str().unwrap()]);
    assert_eq!(code(&o), 2, "{}", stdout(&o));
    assert!(stderr(&o).contains("not improved"), "{}", stderr(&o));
    assert!(!not_saved.exists(), "a worse change was saved");
    // D1/D2: a `--save` target that is not this service's operator is refused before any
    // trial runs, and left as it was.
    let foreign = env.path("Cargo.toml");
    std::fs::write(&foreign, "[package]\nname = \"app\"\n").unwrap();
    let proves_before = std::fs::read_dir(env.data().join("runs")).unwrap().count();
    let bad = env.run(&[
        "prove",
        "last",
        "--with",
        "layers.concurrent_limit.operations=8",
        "--trial",
        "400ms",
        "--save",
        foreign.to_str().unwrap(),
        "-o",
        "json",
    ]);
    assert_eq!(code(&bad), 2, "{}", stdout(&bad));
    assert_eq!(error_code(&bad), "usage.invalid_argument");
    assert_eq!(
        std::fs::read_to_string(&foreign).unwrap(),
        "[package]\nname = \"app\"\n"
    );
    assert_eq!(
        std::fs::read_dir(env.data().join("runs")).unwrap().count(),
        proves_before,
        "no trial ran"
    );
    // The last prove is still the worse one.
    let last_p = env.run(&["show", "last-prove", "-o", "json"]);
    assert_eq!(json(&last_p)["prove_id"], wv["prove_id"]);
    let pv = wv;
    assert_eq!(code(&last_p), 0, "{}", stderr(&last_p));
    assert_eq!(json(&last_p)["prove_id"], pv["prove_id"]);
    assert_eq!(json(&last_p)["schema"], "oprobe.prove/11");
    // Run-only flags on a prove result are refused cleanly instead of silently ignored.
    for extra in [
        &["--by", "stage"][..],
        &["--detail"][..],
        &["--since", "100ms"][..],
    ] {
        let mut args = vec!["show", "last-prove"];
        args.extend_from_slice(extra);
        args.extend(["-o", "json"]);
        let bad = env.run(&args);
        assert_eq!(code(&bad), 2, "{extra:?}: {}", stdout(&bad));
        assert_eq!(error_code(&bad), "usage.invalid_argument");
    }
}

/// D3: the hint for an unreadable prove result never suggests a `show --rm` that would match
/// something else: a file outside the store (whose stem prefix-matches a stored run) is to be
/// deleted as a file; only a stored prove named by its full id is removed with `--rm`.
#[test]
fn an_unreadable_prove_hint_never_removes_an_unrelated_run() {
    let env = Env::new();
    let o = env.run(&run_args(&["memory://"], &["-q", "-o", "json"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let run_id = json(&o)["runs"][0]["run_id"].as_str().unwrap().to_owned();
    // `20261125.prove.json` next to the user's files: its stem prefixes the stored run's id.
    let outside = env.path(&format!("{}.prove.json", &run_id[..8]));
    std::fs::write(
        &outside,
        r#"{"schema":"oprobe.prove/1","prove_id":"x","verdict":"improved"}"#,
    )
    .unwrap();
    let o = env.run(&["show", outside.to_str().unwrap(), "-o", "json"]);
    assert_eq!(code(&o), 2, "{}", stdout(&o));
    let hint = json(&o)["error"]["hint"].as_str().unwrap().to_owned();
    assert!(!hint.contains("--rm"), "{hint}");
    assert!(hint.contains("delete the file"), "{hint}");
    assert_eq!(env.runs().len(), 1);
    // A stored prove, named by its full id, is removed with `--rm ID`.
    let id = "20200101-000000-0001";
    std::fs::write(
        env.data().join(format!("runs/{id}.prove.json")),
        r#"{"schema":"oprobe.prove/1"}"#,
    )
    .unwrap();
    let o = env.run(&["show", id, "-o", "json"]);
    assert_eq!(code(&o), 2, "{}", stdout(&o));
    let hint = json(&o)["error"]["hint"].as_str().unwrap().to_owned();
    assert!(hint.contains(&format!("oprobe show --rm {id}")), "{hint}");
}

/// W5/W6: a file oprobe cannot read says what it is and which command takes it: random bytes
/// are "not an oprobe run file" (a usage error, not `internal`), a prove result passed to
/// `prove` is a prove result, a run's sidecar points at its run.
#[test]
fn files_that_are_not_runs_say_what_they_are() {
    let env = Env::new();
    let junk = env.path("junk.bin");
    let bytes: Vec<u8> = (0..2048u32).map(|i| (i * 7919 % 251) as u8).collect();
    std::fs::write(&junk, bytes).unwrap();
    let o = env.run(&["show", junk.to_str().unwrap(), "-o", "json"]);
    assert_eq!(code(&o), 2, "{}", stdout(&o));
    let e = &json(&o)["error"];
    assert_eq!(e["code"], "usage.invalid_argument", "{e}");
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("not an oprobe run file"),
        "{e}"
    );
    assert!(e["hint"].is_string(), "{e}");
    // A run's sidecar.
    let o = env.run(&run_args(&["memory://"], &["-q", "-o", "json"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let run_id = json(&o)["runs"][0]["run_id"].as_str().unwrap().to_owned();
    let sidecar = env.data().join(format!("runs/{run_id}.json"));
    assert!(sidecar.is_file());
    let o = env.run(&["prove", sidecar.to_str().unwrap(), "-o", "json"]);
    assert_eq!(code(&o), 2, "{}", stdout(&o));
    let e = &json(&o)["error"];
    assert!(e["message"].as_str().unwrap().contains("sidecar"), "{e}");
    assert!(
        e["hint"]
            .as_str()
            .unwrap()
            .contains(&format!("{run_id}.oprobe")),
        "{e}"
    );
    // A prove result passed to `prove`.
    let fake = env.path("x.prove.json");
    std::fs::write(
        &fake,
        format!(
            r#"{{"schema":"oprobe.prove/10","prove_id":"20200101-000000-0001","run_id":"{run_id}","verdict":"improved"}}"#
        ),
    )
    .unwrap();
    let o = env.run(&["prove", fake.to_str().unwrap(), "-o", "json"]);
    assert_eq!(code(&o), 2, "{}", stdout(&o));
    let e = &json(&o)["error"];
    assert!(
        e["message"].as_str().unwrap().contains("prove result"),
        "{e}"
    );
    let hint = e["hint"].as_str().unwrap();
    assert!(hint.contains(&run_id) && !hint.contains("versions"), "{e}");
}

/// U2: a run file is recognised by its content, whatever its name. 9.3.3 took a name with no
/// `/` that did not end in `.oprobe` or `.json` for a run reference, and refused it.
#[test]
fn a_run_file_is_a_file_whatever_its_name() {
    let env = Env::new();
    let o = env.run(&["run", "memory://", "-d", "1s", "--set", "warmup=0s", "-q"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let stored = std::fs::read_dir(env.data().join("runs"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "oprobe"))
        .unwrap();
    std::fs::copy(&stored, env.path("profile")).unwrap();
    let o = env
        .cmd()
        .current_dir(env.dir.path())
        .args(["show", "profile", "-o", "json"])
        .output()
        .unwrap();
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(json(&o)["report"]["summary"].is_object());
}

/// U6: `[defaults] color` applies when `--color` is not given (9.3.3 validated it and never
/// used it); the flag still wins.
#[test]
fn the_config_file_sets_the_colors() {
    let env = Env::new();
    std::fs::write(env.path("config.toml"), "[defaults]\ncolor = \"always\"\n").unwrap();
    let raw = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_oprobe"))
            .env("OPROBE_DATA_DIR", env.data())
            .env("OPROBE_CONFIG", env.path("config.toml"))
            .env_remove("NO_COLOR")
            .args(["run", "memory://", "-d", "1s", "--set", "warmup=0s", "-q"])
            .args(extra)
            .output()
            .unwrap()
    };
    let o = raw(&[]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(stdout(&o).contains("\x1b["), "colored: {}", stdout(&o));
    let o = raw(&["--color", "never"]);
    assert!(!stdout(&o).contains("\x1b["), "{}", stdout(&o));
}

/// U8: a usage error in JSON keeps clap's whole message: the missing argument's name too.
#[test]
fn a_json_usage_error_names_the_missing_argument() {
    let env = Env::new();
    let o = env.run(&["prove", "-o", "json"]);
    assert_eq!(code(&o), 2, "{}", stderr(&o));
    let msg = json(&o)["error"]["message"].as_str().unwrap().to_owned();
    assert!(msg.contains("<RUN>"), "{msg}");
}

/// U5: a config file that does not parse gets the config file's hint, not the operator
/// file's ("The operator file is not valid: Fix the field…").
#[test]
fn an_invalid_config_file_gets_its_own_hint() {
    let env = Env::new();
    std::fs::write(env.path("config.toml"), "[defaults]\nbogus = 1\n").unwrap();
    let o = env.run(&["run", "memory://", "-d", "1s", "-o", "json"]);
    assert_eq!(code(&o), 2, "{}", stderr(&o));
    let hint = json(&o)["error"]["hint"].as_str().unwrap().to_owned();
    assert!(!hint.contains("operator file"), "{hint}");
    assert!(hint.starts_with("fix the key"), "{hint}");
}

/// U3: a run whose window is shorter than its warm-up is refused with a command that changes
/// the outcome (9.3.3 hinted the very command that made the run).
#[test]
fn a_refused_prove_hints_a_command_that_changes_the_outcome() {
    let env = Env::new();
    let o = env.run(&["run", "memory://", "-d", "1s", "--set", "warmup=2s", "-q"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let o = env.run(&["prove", "last", "-o", "json"]);
    assert_eq!(code(&o), 2, "{}", stdout(&o));
    let hint = json(&o)["error"]["hint"].as_str().unwrap().to_owned();
    assert!(hint.contains("warmup=500ms"), "{hint}");
}

/// N1: a warm-up nobody set takes at most half the window, so a short run can be proved;
/// one that was set is kept.
#[test]
fn an_unset_warmup_fits_a_short_window() {
    let env = Env::new();
    let o = env.run(&["run", "memory://", "-d", "1s", "-o", "json", "--detail"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(!stderr(&o).contains("warmup"), "{}", stderr(&o));
    assert_eq!(json(&o)["runs"][0]["report"]["workload"]["warmup_s"], 0.5);
    let o = env.run(&[
        "run",
        "memory://",
        "-d",
        "1s",
        "--set",
        "warmup=0s",
        "-o",
        "json",
        "--detail",
    ]);
    assert_eq!(json(&o)["runs"][0]["report"]["workload"]["warmup_s"], 0.0);
}

/// One spelling per knob (11.0): a workload setting with a flag is refused by `--set`, with
/// the flag in the hint (9.3.3 ran `-c 4 --set concurrency=8` with 8, silently; 10.x refused
/// only the two when they disagreed).
#[test]
fn a_workload_setting_with_a_flag_is_refused_by_set() {
    let env = Env::new();
    for set in ["concurrency=8", "concurrency=4"] {
        let o = env.run(&["run", "memory://", "-c", "4", "--set", set, "--dry-run"]);
        assert_eq!(code(&o), 2, "{}", stderr(&o));
        assert!(stderr(&o).contains("has a flag"), "{}", stderr(&o));
        let value = set.split_once('=').unwrap().1;
        assert!(
            stderr(&o).contains(&format!("-c {value}")),
            "{}",
            stderr(&o)
        );
    }
}

/// N3: a run of several operators names each run it made (9.3.3 printed a generic
/// `oprobe show RUN --detail`).
#[test]
fn a_run_of_several_operators_names_its_runs() {
    let env = Env::new();
    let o = env.run(&["run", "memory://", "memory://", "-d", "1s"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let list = json(&env.run(&["show", "--list", "-o", "json"]));
    let ids: Vec<String> = list["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 2, "{list}");
    for id in ids {
        assert!(
            stdout(&o).contains(&format!("oprobe show {id} --detail")),
            "{}",
            stdout(&o)
        );
    }
}

/// A run whose operator carries `layers.tail_cut` warms up until the layer has its samples,
/// as `prove`'s trials do: 9.9 measured an 8 s run of a proven `op.toml` before the layer cut
/// anything (p99 unchanged) and reported "No finding" (9.10 V1). The warm-up holds against a
/// `--set warmup` too: `next` lines carry one.
#[test]
fn a_run_with_tail_cut_warms_up_for_the_layers_samples() {
    let env = Env::new();
    let base = ["run", "lab://demo", "-d", "2s", "--dry-run", "-o", "json"];
    for extra in [
        &[][..],
        &["--set", "warmup=500ms"][..],
        &["--set", "warmup=0s"][..],
    ] {
        let mut args = base.to_vec();
        args.extend_from_slice(&["--set", "layers.tail_cut=on"]);
        args.extend_from_slice(extra);
        let o = env.run(&args);
        assert_eq!(code(&o), 0, "{}", stderr(&o));
        let v = json(&o);
        validate("plan", &v);
        assert!(v["plans"][0]["warmup_s"].as_f64().unwrap() >= 2.0, "{v}");
        assert!(v["warnings"].to_string().contains("TailCutLayer"), "{v}");
    }
    // Without the layer, the warm-up is as before.
    let o = env.run(&base);
    assert!(json(&o)["plans"][0]["warmup_s"].as_f64().unwrap() < 1.0);
}

/// First contact: `--dry-run` checks access, with the requests the run opens with (list one
/// key; write and delete a 1-byte probe under the run prefix, unless `--read-only`), and
/// stores nothing. 9.x planned an unreachable endpoint as cheerfully as a reachable one.
#[test]
fn a_dry_run_checks_access() {
    let env = Env::new();
    let o = env.run(&run_args(&["lab://clean"], &["--dry-run", "-o", "json"]));
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v = json(&o);
    validate("plan", &v);
    let access = &v["plans"][0]["access"];
    assert_eq!(access["list"], true, "{v}");
    assert_eq!(access["write_delete"], true, "{v}");
    assert!(access["error"].is_null(), "{v}");
    let t = stdout(&env.run(&run_args(&["lab://clean"], &["--dry-run"])));
    assert!(t.contains("access: list ✓ · write + delete ✓"), "{t}");
    // --read-only writes nothing, not even the probe.
    let v = json(&env.run(&run_args(
        &["lab://clean"],
        &[
            "--dry-run",
            "--read-only",
            "--existing",
            "data/",
            "-o",
            "json",
        ],
    )));
    assert_eq!(v["plans"][0]["access"]["list"], true, "{v}");
    assert!(v["plans"][0]["access"]["write_delete"].is_null(), "{v}");
    assert!(env.runs().is_empty());

    // An endpoint nobody answers: the plan is still printed, with the error and its exit
    // code.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let endpoint = format!("options.endpoint=http://127.0.0.1:{port}");
    let refused: Vec<&str> = vec![
        "run",
        "s3://bkt/x",
        "--set",
        &endpoint,
        "--set",
        "http.proxy=none",
        "--set",
        "options.access_key_id=x",
        "--set",
        "options.secret_access_key=x",
        "--set",
        "options.region=us-east-1",
        "--dry-run",
    ];
    let mut args = refused.clone();
    args.extend(["-o", "json"]);
    let o = env.run(&args);
    assert_eq!(code(&o), 1, "{}", stderr(&o));
    let v = json(&o);
    validate("plan", &v);
    let access = &v["plans"][0]["access"];
    assert_eq!(access["list"], false, "{v}");
    assert_eq!(access["error"]["code"], "net.unreachable", "{v}");
    let o = env.run(&refused);
    assert_eq!(code(&o), 1, "{}", stderr(&o));
    let t = stdout(&o);
    assert!(t.contains("access:") && t.contains("refused"), "{t}");
    assert!(env.runs().is_empty());
}

/// 12.0: listing the runs sweeps what crashed runs left a day ago, never the file of a run
/// still going, however long ago it was last written (a slow run writes nothing for long: its
/// file was deleted, the run could not be saved and everything it measured was lost).
#[test]
fn listing_runs_never_deletes_the_file_of_a_live_run() {
    let env = Env::new();
    let child = env
        .cmd()
        .args(["run", "lab://clean", "-d", "6s", "-c", "1", "--rate", "1"])
        .args(["--objects", "4", "--object-size", "4KiB"])
        .args(["--set", "warmup=0s", "-q"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let in_progress = || -> Option<PathBuf> {
        std::fs::read_dir(env.data().join("runs"))
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| p.to_string_lossy().ends_with(".oprobe.tmp"))
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let tmp = loop {
        if let Some(p) = in_progress() {
            break p;
        }
        assert!(std::time::Instant::now() < deadline, "the run never began");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    // While the dataset is prepared, and in the window.
    for _ in 0..3 {
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 86_400);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&tmp)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let o = env.run(&["show", "--list", "-o", "json"]);
        assert_eq!(code(&o), 0, "{}", stderr(&o));
        assert!(tmp.exists(), "the live run's file was swept");
        std::thread::sleep(std::time::Duration::from_millis(700));
    }
    let o = child.wait_with_output().unwrap();
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_eq!(env.runs().len(), 1);
}

/// 12.0: an operator the spent budget refuses does not discard the runs before it: they are
/// printed, then the error (exit 4). Before, stdout held the error alone.
#[test]
fn a_later_operator_the_budget_refuses_keeps_the_finished_runs() {
    let env = Env::new();
    let args = [
        "run",
        "memory://a",
        "memory://b",
        "--max-requests",
        "83",
        "--set",
        "max_ops=80",
        "--set",
        "warmup=0s",
        "--set",
        r#"mix=[{"op":"write","size":"1KiB"}]"#,
    ];
    let mut a = args.to_vec();
    a.extend(["-o", "json"]);
    let o = env.run(&a);
    assert_eq!(code(&o), 4, "{}", stderr(&o));
    let v = json(&o);
    validate("run", &v);
    assert_eq!(error_code(&o), "safety.budget_exceeded");
    let runs = v["runs"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    assert_eq!(runs.len(), 1, "{v:#}");
    assert!(runs[0]["brief"]["partial"].is_null(), "{v:#}");
    assert_eq!(runs[0]["brief"]["numbers"]["ops_count"], 80, "{v:#}");
    let o = env.run(&args);
    assert_eq!(code(&o), 4, "{}", stderr(&o));
    assert!(stdout(&o).contains("ops/s"), "the brief: {}", stdout(&o));
    assert!(
        stderr(&o).contains("request budget spent"),
        "{}",
        stderr(&o)
    );
}

/// 12.0: the re-read that verifies a whole run's writes is optional work for the byte budget
/// too: it stops where the budget ends, and the run is whole (exit 0). It was partial, exit 4.
#[test]
fn verification_past_the_byte_budget_leaves_the_run_whole() {
    let env = Env::new();
    let o = env.run(&[
        "run",
        "memory://",
        "-c",
        "1",
        "--set",
        "max_ops=80",
        "--set",
        "warmup=0s",
        "--set",
        r#"mix=[{"op":"write","size":"1KiB"}]"#,
        // The 80 KiB the window writes, the preflight's probe, and part of the re-read.
        "--max-bytes",
        "82001",
        "-o",
        "json",
    ]);
    assert_eq!(code(&o), 0, "{}\n{}", stdout(&o), stderr(&o));
    let v = json(&o);
    assert!(v["error"].is_null(), "{v:#}");
    let run = &v["runs"][0]["brief"];
    assert!(run["partial"].is_null(), "{v:#}");
    assert_eq!(run["numbers"]["ops_count"], 80, "{v:#}");
}

/// A refused argument says in text what the JSON says: the presets, and where a service option
/// goes (18.2: `--preset smal-files` listed none, and `--region` was answered `--version`).
#[test]
fn a_refused_argument_hints_in_text_too() {
    let env = Env::new();
    let o = env.run(&["run", "memory://", "--preset", "smal-files"]);
    assert_eq!(code(&o), 2);
    let said = stderr(&o);
    assert!(said.contains("did you mean `small-files`?"), "{said}");
    assert!(said.contains("range-reads"), "{said}");
    let args = ["run", "s3://b/x", "--region", "eu-west-1"];
    let o = env.run(&args);
    assert_eq!(code(&o), 2);
    let said = stderr(&o);
    assert!(said.contains("--set options.region="), "{said}");
    assert!(!said.contains("--version"), "{said}");
    let o = env.cmd().args(args).args(["-o", "json"]).output().unwrap();
    let hint = json(&o)["error"]["hint"].to_string();
    assert!(hint.contains("--set options.region="), "{hint}");
}

/// `prove last-prove`: a proof is not a run, and the error names the run it proved.
#[test]
fn proving_a_proof_names_its_run() {
    let env = Env::new();
    let runs = env.data().join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    std::fs::write(
        runs.join("20260101-000000-0000.prove.json"),
        r#"{"prove_id":"20260101-000000-0000","run_id":"20260101-000000-1111","verdict":"improved"}"#,
    )
    .unwrap();
    let o = env.run(&["prove", "last-prove", "-o", "json"]);
    assert_eq!(code(&o), 2);
    let e = json(&o)["error"].clone();
    assert_eq!(e["code"], "usage.unknown_run");
    assert!(e["message"].as_str().unwrap().contains("is a proof"), "{e}");
    assert!(
        e["hint"].as_str().unwrap().contains("20260101-000000-1111"),
        "{e}"
    );
}
