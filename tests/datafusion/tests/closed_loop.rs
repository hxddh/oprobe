//! The whole loop on a real engine, for five kinds of trouble: what DataFusion does is recorded, the
//! recording is replayed and explained, a change is proved on the replay, and the change, given to
//! DataFusion as OpenDAL's string configuration, gains what was proved.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};

use datafusion::common::runtime::{JoinSetTracer, set_join_set_tracer};
use datafusion::dataframe::DataFrameWriteOptions;
use datafusion::prelude::*;
use futures::future::BoxFuture;
use object_store_opendal::OpendalStore;
use opendal::Operator;
use serde_json::Value;

/// How far the gain in the engine may be from the one proved on its replay, as a share of the
/// time a query took before.
const TOLERANCE: f64 = 0.15;

type Task = Box<dyn Any + Send>;

/// DataFusion's tasks belong to the query that started them.
struct Follow;

impl JoinSetTracer for Follow {
    fn trace_future(&self, f: BoxFuture<'static, Task>) -> BoxFuture<'static, Task> {
        Box::pin(oprobe_trace::same_label(f))
    }
    fn trace_block(&self, f: Box<dyn FnOnce() -> Task + Send>) -> Box<dyn FnOnce() -> Task + Send> {
        f
    }
}

const QUERIES: [(&str, &str); 3] = [
    ("agg", "select g, sum(v) from t group by g"),
    ("point", "select h from t where id = 1234567"),
    ("top", "select id, h from t order by h limit 10"),
];

struct Lab {
    server: Child,
    endpoint: String,
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

fn bin() -> PathBuf {
    let path = std::env::var_os("OPROBE_BIN").expect("OPROBE_BIN: the absolute path of the oprobe binary to test");
    path.into()
}

/// `oprobe lab SCENARIO`.
async fn lab(scenario: &str) -> Lab {
    let port = (std::net::TcpListener::bind("127.0.0.1:0").unwrap())
        .local_addr()
        .unwrap()
        .port();
    let addr = format!("127.0.0.1:{port}");
    let server = Command::new(bin())
        .args(["lab", scenario, "--bind", &addr, "-q"])
        .spawn()
        .unwrap();
    let lab = Lab {
        server,
        endpoint: format!("http://{addr}"),
    };
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(&addr).await.is_ok() {
            return lab;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the lab did not start");
}

fn oprobe(dir: &Path, args: &[&str]) -> Value {
    let out = Command::new(bin())
        .args(args)
        .args(["-o", "json"])
        .env("OPROBE_DATA_DIR", dir.join("data"))
        .env("OPROBE_CONFIG", dir.join("config.toml"))
        .env("AWS_ACCESS_KEY_ID", "lab")
        .env("AWS_SECRET_ACCESS_KEY", "lab")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "oprobe {args:?}: {said}");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The operator an application builds from a configuration: the service's options and `layers`.
fn operator(lab: &Lab, layers: &[(String, String)]) -> Operator {
    Operator::via_iter("s3", options(lab, layers)).unwrap()
}

fn options(lab: &Lab, layers: &[(String, String)]) -> Vec<(String, String)> {
    let service = [
        ("bucket", "lab"),
        ("root", "/df/"),
        ("region", "us-east-1"),
        ("endpoint", &lab.endpoint),
        ("access_key_id", "lab"),
        ("secret_access_key", "lab"),
        ("disable_config_load", "true"),
    ];
    let service = service.map(|(k, v)| (k.to_owned(), v.to_owned()));
    service.into_iter().chain(layers.iter().cloned()).collect()
}

fn session(op: &Operator) -> SessionContext {
    let ctx = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(8));
    let url = url::Url::parse("s3://lab").unwrap();
    ctx.register_object_store(&url, Arc::new(OpendalStore::new(op.clone())));
    ctx
}

/// Twelve parquet files of 200 000 rows.
async fn load(op: &Operator) {
    for f in 0..12 {
        let rows = format!(
            "select value as id, value % 97 as g, value * 1.7 as v, \
             (value * 2654435761) % 4294967291 as h \
             from generate_series({}, {})",
            f * 200_000,
            f * 200_000 + 199_999
        );
        let one_file = DataFrameWriteOptions::new().with_single_file_output(true);
        (session(op).sql(&rows).await.unwrap())
            .write_parquet(&format!("s3://lab/t/{f}.parquet"), one_file, None)
            .await
            .unwrap();
    }
}

/// What the engine does, each a unit of work.
#[derive(Clone, Copy, PartialEq)]
enum Work {
    /// Three queries, one after another.
    Query,
    /// The table written again, as eight files.
    Rewrite,
}

impl Work {
    /// One round; how long it took, in ms.
    async fn round(self, op: &Operator, n: usize) -> f64 {
        let start = Instant::now();
        match self {
            Self::Query => {
                for (name, sql) in QUERIES {
                    let ctx = session(op);
                    let rows = oprobe_trace::label(name, async {
                        ctx.register_parquet("t", "s3://lab/t/", ParquetReadOptions::default())
                            .await?;
                        ctx.sql(sql).await?.collect().await
                    });
                    assert!(!rows.await.unwrap().is_empty());
                }
            }
            Self::Rewrite => {
                let ctx = session(op);
                let to = format!("s3://lab/out{}/", n % 4);
                let done = oprobe_trace::label("rewrite", async {
                    ctx.register_parquet("t", "s3://lab/t/", ParquetReadOptions::default())
                        .await?;
                    let all = ctx.sql("select * from t").await?;
                    all.write_parquet(&to, DataFrameWriteOptions::new(), None).await
                });
                done.await.unwrap();
            }
        }
        start.elapsed().as_secs_f64() * 1e3
    }

    /// Rounds for `time` and at least `least`; their mean, in ms.
    async fn rounds(self, op: &Operator, time: Duration, least: usize) -> f64 {
        let (start, mut n, mut sum) = (Instant::now(), 0, 0.0);
        while n < least || start.elapsed() < time {
            sum += self.round(op, n).await;
            n += 1;
        }
        sum / n as f64
    }
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// One at a time: the trace layer is registered under one name, and they would measure each other.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The loop on `scenario`: it has to find `finding`, and its remedy to gain in the engine what it
/// gained on the replay.
async fn closes(scenario: &str, work: Work, finding: &str) {
    let _one = ONE.lock().await;
    opendal::install_default();
    // The other tests of this process may have set it.
    let _ = set_join_set_tracer(&Follow);
    let dir = tempfile::tempdir().unwrap();
    let lab = lab(scenario).await;
    let plain = pairs(&[("layers", "timeout,retry")]);
    load(&operator(&lab, &plain)).await;

    // Record: the layer is named in the configuration, which also says how the operator is built.
    let layers = pairs(&[("layers", "oprobe_trace,timeout,retry")]);
    let cfg = oprobe_trace::Config::default()
        .proxy(None)
        .record_workload(200_000)
        .declare_uri(("s3://", options(&lab, &layers)));
    let handle = oprobe_trace::register(cfg);
    let recorded = operator(&lab, &layers);
    let least = if work == Work::Query { 15 } else { 45 };
    work.rounds(&recorded, Duration::from_secs(12), least).await;
    let file = dir.path().join("engine.oprobe");
    handle.save(&file).unwrap();
    for u in &handle.snapshot().units {
        // Its listing, twelve footers and at least one read, in whichever task they ran.
        assert!(u.units_count >= 15 && u.ops_per_unit >= 14.0, "{u:?}");
    }

    // Replay and explain.
    let endpoint = format!("options.endpoint={}", lab.endpoint);
    let run = oprobe(
        dir.path(),
        &[
            "run",
            "s3://lab/replay",
            "--set",
            &endpoint,
            "--set",
            "options.region=us-east-1",
            "--set",
            "http.proxy=none",
            "--replay",
            file.to_str().unwrap(),
        ],
    );
    let codes: Vec<&str> = (run["runs"][0]["brief"]["findings"].as_array().unwrap().iter())
        .filter_map(|f| f["code"].as_str())
        .collect();
    assert!(codes.contains(&finding), "{scenario}: {codes:?}");

    // Prove.
    let proof = oprobe(dir.path(), &["prove", "last", finding]);
    assert_eq!(proof["verdict"], "improved", "{scenario}: {proof:#}");
    assert_eq!(proof["objective"], "unit_mean");
    println!("{scenario}: {} {}", proof["lead"], proof["objective_delta"]);
    let proved = proof["objective_delta"]["estimate"].as_f64().unwrap();
    let change: Vec<(String, String)> = (proof["diff"]["options"].as_str().unwrap().lines())
        .map(|l| l.split_once('=').unwrap())
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();

    // Apply it in the engine, in place of the operator it had and in turns with it, so that
    // whatever else the machine does meets both. Never both at once: they would share a limit.
    let (before, after) = (operator(&lab, &plain), operator(&lab, &change));
    // The tail cut learns what is usual from its first operations.
    work.rounds(&after, Duration::ZERO, 3).await;
    let (mut a, mut b) = (0.0, 0.0);
    for _ in 0..3 {
        a += work.rounds(&before, Duration::from_secs(8), 6).await;
        // What the one spent of a rate is not the other's to wait for.
        tokio::time::sleep(Duration::from_secs(2)).await;
        b += work.rounds(&after, Duration::from_secs(8), 6).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let real = b / a - 1.0;
    println!(
        "{scenario}: proved {:+.1} %, in DataFusion {:+.1} % ({:.0} → {:.0} ms a round)",
        proved * 100.0,
        real * 100.0,
        a / 3.0,
        b / 3.0
    );
    assert!(
        (real - proved).abs() <= TOLERANCE,
        "{scenario}: proved {proved:+.3}, in DataFusion {real:+.3}"
    );
}

/// 3 % of the answers are 20 times slower.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_answers_to_queries() {
    closes("stragglers", Work::Query, "tail_stragglers").await;
}

/// More than 8 requests at once are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_limit_on_requests_in_flight() {
    closes("throttle", Work::Query, "throttling").await;
}

/// 6 % of the requests fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failing_requests() {
    closes("flaky", Work::Query, "errors").await;
}

/// The refusals, met by writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_limit_on_requests_in_flight_of_a_rewrite() {
    closes("throttle", Work::Rewrite, "throttling").await;
}

/// The slow answers, met by writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_answers_to_a_rewrite() {
    closes("stragglers", Work::Rewrite, "tail_stragglers").await;
}
