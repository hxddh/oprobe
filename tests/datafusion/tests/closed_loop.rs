//! The whole loop on a real engine: DataFusion's queries are recorded, the recording is replayed
//! and explained, a change is proved on the replay, and the change, given to DataFusion as
//! OpenDAL's string configuration, gains what was proved.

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
use opendal::{Operator, OperatorRegistry};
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

/// `oprobe lab stragglers`: 3 % of its answers are 20 times slower.
async fn lab() -> Lab {
    let port = (std::net::TcpListener::bind("127.0.0.1:0").unwrap())
        .local_addr()
        .unwrap()
        .port();
    let addr = format!("127.0.0.1:{port}");
    let server = Command::new(bin())
        .args(["lab", "stragglers", "--bind", &addr, "-q"])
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

/// Every query once, each a unit of work; how long they took in all, in ms.
async fn round(op: &Operator) -> f64 {
    let start = Instant::now();
    for (name, sql) in QUERIES {
        let ctx = session(op);
        let rows = oprobe_trace::label(name, async {
            ctx.register_parquet("t", "s3://lab/t/", ParquetReadOptions::default())
                .await?;
            ctx.sql(sql).await?.collect().await
        });
        assert!(!rows.await.unwrap().is_empty());
    }
    start.elapsed().as_secs_f64() * 1e3
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_proved_on_a_replay_gains_as_much_in_the_engine() {
    opendal::install_default();
    set_join_set_tracer(&Follow).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let lab = lab().await;
    load(&operator(&lab, &[])).await;

    // Record: the layer is named in the configuration, which also says how the operator is built.
    let layers = [("layers", "oprobe_trace,timeout,retry")];
    let layers = layers.map(|(k, v)| (k.to_owned(), v.to_owned()));
    let cfg = oprobe_trace::Config::default()
        .proxy(None)
        .record_workload(200_000)
        .declare_uri(("s3://", options(&lab, &layers)));
    let (trace, handle) = oprobe_trace::layer(cfg);
    OperatorRegistry::get().register_layer("oprobe_trace", move |_| Ok(trace.clone()));
    let recorded = operator(&lab, &layers);
    for _ in 0..25 {
        round(&recorded).await;
    }
    let file = dir.path().join("engine.oprobe");
    handle.save(&file).unwrap();
    let units = handle.snapshot().units;
    assert_eq!(units.len(), 3, "{units:?}");
    for u in &units {
        // Its listing, twelve footers and at least one read, in whichever task they ran.
        assert!(u.units_count == 25 && u.ops_per_unit >= 14.0, "{u:?}");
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
    assert!(codes.contains(&"tail_stragglers"), "{codes:?}");

    // Prove.
    let proof = oprobe(dir.path(), &["prove", "last", "tail_stragglers"]);
    assert_eq!(proof["verdict"], "improved", "{proof:#}");
    assert_eq!(proof["objective"], "unit_mean");
    println!("{} {}", proof["lead"], proof["objective_delta"]);
    let proved = proof["objective_delta"]["estimate"].as_f64().unwrap();
    let change: Vec<(String, String)> = (proof["diff"]["options"].as_str().unwrap().lines())
        .map(|l| l.split_once('=').unwrap())
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();

    // Apply it in the engine, beside the operator it replaces: rounds in turn, so that whatever
    // else the machine does meets both.
    let layers = layers.map(|(k, _)| (k, "timeout,retry".to_owned()));
    let (before, after) = (operator(&lab, &layers), operator(&lab, &change));
    for _ in 0..3 {
        // The tail cut learns what is usual from its first operations.
        round(&after).await;
    }
    let (mut a, mut b) = (0.0, 0.0);
    for _ in 0..50 {
        a += round(&before).await;
        b += round(&after).await;
    }
    let real = b / a - 1.0;
    println!(
        "proved {:+.1} %, in DataFusion {:+.1} % ({:.0} → {:.0} ms a query)",
        proved * 100.0,
        real * 100.0,
        a / 150.0,
        b / 150.0
    );
    assert!(
        (real - proved).abs() <= TOLERANCE,
        "proved {proved:+.3}, in DataFusion {real:+.3}"
    );
}
