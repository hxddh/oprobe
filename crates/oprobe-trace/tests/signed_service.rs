//! A service that signs its requests (GCS), on a transport that answers in this process.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use opendal_core::{
    Buffer, HttpBody, HttpTransport, HttpTransporter, OperationContext, Operator, Result,
};
use oprobe_trace::{Config, Exporter, Handle, RequestRecord};

/// `{"type":"authorized_user","client_id":"id","client_secret":"SECRET","refresh_token":"REFRESH"}`
const CREDENTIAL: &str = "eyJ0eXBlIjoiYXV0aG9yaXplZF91c2VyIiwiY2xpZW50X2lkIjoiaWQiLCJjbGllbnRfc2VjcmV0IjoiU0VDUkVUIiwicmVmcmVzaF90b2tlbiI6IlJFRlJFU0gifQ==";

/// Google's token service, and a bucket whose objects are zeros.
struct Google {
    /// The status the token service answers with.
    token: u16,
    /// Every other read fails with a 503.
    flaky: Option<AtomicBool>,
}

fn answer(status: u16, body: impl Into<Buffer>) -> http::Response<HttpBody> {
    let body = body.into();
    let n = body.len() as u64;
    http::Response::builder()
        .status(status)
        .header("content-length", n)
        .body(HttpBody::new(futures::stream::iter([Ok(body)]), Some(n)))
        .unwrap()
}

impl HttpTransport for Google {
    async fn fetch(&self, req: http::Request<Buffer>) -> Result<http::Response<HttpBody>> {
        let uri = req.uri();
        if uri.host() != Some("storage.test") {
            return Ok(answer(
                self.token,
                r#"{"access_token":"TOKEN","expires_in":3600,"token_type":"Bearer"}"#,
            ));
        }
        if uri.query().is_some_and(|q| q.contains("alt=media")) {
            // Late enough for concurrent reads to overlap.
            tokio::time::sleep(Duration::from_millis(1)).await;
            if let Some(f) = &self.flaky
                && f.fetch_xor(true, Ordering::Relaxed)
            {
                return Ok(answer(503, "slow down"));
            }
            let range = req.headers().get("range").and_then(|r| r.to_str().ok());
            let (from, to) = range
                .and_then(|r| r.strip_prefix("bytes="))
                .and_then(|r| r.split_once('-'))
                .map_or((0, 999), |(a, b)| {
                    (a.parse().unwrap(), b.parse().unwrap_or(999))
                });
            return Ok(answer(206, vec![0u8; to - from + 1]));
        }
        Ok(answer(
            200,
            r#"{"kind":"storage#object","name":"dst","bucket":"b","size":"1000","generation":"1","etag":"e","updated":"2026-01-01T00:00:00Z"}"#,
        ))
    }
}

fn operator(google: Google, config: Config) -> (Operator, Handle) {
    let (trace, handle) = oprobe_trace::layer(config.keep_http_transport(true));
    let gcs = opendal_service_gcs::Gcs::default()
        .bucket("b")
        .endpoint("https://storage.test")
        .credential(CREDENTIAL)
        .disable_config_load()
        .disable_vm_metadata();
    let context = OperationContext::new().with_http_transport(HttpTransporter::new(google));
    let op = Operator::new(gcs)
        .unwrap()
        .with_context(context)
        .layer(trace);
    (op, handle)
}

fn saved(handle: &Handle, name: &str) -> serde_json::Value {
    let dir = std::env::temp_dir().join(format!("oprobe-signed-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("p.oprobe");
    handle.save(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    for secret in ["SECRET", "REFRESH", "TOKEN"] {
        assert!(!text.contains(secret), "{secret}");
    }
    serde_json::from_str(&text).unwrap()
}

/// Until 1.6.2 the token request was a `PutObject` of the operation that waited for it, and the
/// token service the endpoint of the trace.
#[tokio::test]
async fn a_token_request_is_not_storage_traffic() {
    let google = Google {
        token: 200,
        flaky: None,
    };
    let (op, handle) = operator(google, Config::default());
    assert_eq!(op.read_with("k").range(0..1000).await.unwrap().len(), 1000);
    let s = handle.snapshot();
    let apis: Vec<_> = s.apis.iter().map(|a| (a.api.label(), a.count)).collect();
    assert_eq!(apis, [("GetObject", 1), ("Control", 1)]);
    assert_eq!(s.verbs[0].requests_per_op, 1.0);
    assert_eq!(s.connections.requests, 2, "both were sent");
    assert_eq!((s.bytes.backend_down, s.bytes.backend_up), (1000, 0));
    assert_eq!(
        (s.bytes.overread_ratio, s.bytes.request_amplification),
        (1.0, 1.0)
    );
    let doc = saved(&handle, "token");
    assert_eq!(doc["service"]["endpoint"], "https://storage.test");
    let reqs = doc["rows"]["reqs"].as_array().unwrap();
    let control = reqs.iter().find(|r| r["api"] == "Control").unwrap();
    assert_eq!(control["op_id"], 0, "{control}");
}

/// The operation still says why it failed.
#[tokio::test]
async fn a_refused_token_is_a_permission_error() {
    let google = Google {
        token: 403,
        flaky: None,
    };
    let (op, handle) = operator(google, Config::default());
    assert!(op.stat("k").await.is_err());
    let s = handle.snapshot();
    assert_eq!(
        s.resilience.error_classes.get("permission_denied"),
        Some(&1),
        "{:?}",
        s.resilience
    );
}

/// Until 1.6.2 a compose was no operation, and its request a multipart upload's end.
#[cfg(not(feature = "opendal-0-58"))]
#[tokio::test]
async fn a_compose_is_an_operation() {
    let google = Google {
        token: 200,
        flaky: None,
    };
    let (op, handle) = operator(google, Config::default());
    op.compose(["src/a", "src/b"], "dst").await.unwrap();
    let s = handle.snapshot();
    let verbs: Vec<_> = s
        .verbs
        .iter()
        .map(|v| (v.verb.as_str(), v.count, v.errors))
        .collect();
    assert_eq!(verbs, [("compose", 1, 0)]);
    let doc = saved(&handle, "compose");
    let op_id = doc["rows"]["ops"][0]["op_id"].as_u64();
    let reqs = doc["rows"]["reqs"].as_array().unwrap();
    let compose = reqs
        .iter()
        .find(|r| r["api"] == "CopyObject")
        .expect("the class of a copy");
    assert_eq!(compose["service_op"], "ComposeObject");
    assert_eq!(compose["op_id"].as_u64(), op_id);
}

/// Every hook reads the handle, as an application may.
#[derive(Default)]
struct Reads(OnceLock<Handle>, [std::sync::atomic::AtomicU64; 3]);

impl Reads {
    fn snapshot(&self) {
        if let Some(h) = self.0.get() {
            h.snapshot();
        }
    }
}

impl Exporter for Reads {
    fn on_request(&self, _: &RequestRecord) {
        self.1[0].fetch_add(1, Ordering::Relaxed);
        self.snapshot();
    }
    fn on_request_start(&self, _: &RequestRecord) {
        self.1[1].fetch_add(1, Ordering::Relaxed);
        self.snapshot();
    }
    fn on_request_end(&self, _: &RequestRecord) {
        self.1[2].fetch_add(1, Ordering::Relaxed);
        self.snapshot();
    }
    fn on_op(&self, _: &'static str, _: u64, _: bool) {
        self.snapshot();
    }
    fn on_cache(&self, _: u64, _: u64) {
        self.snapshot();
    }
    fn on_retry(&self, _: &'static str, _: Duration) {
        self.snapshot();
    }
    fn on_service(&self, _: &str, _: &str, _: &str) {
        self.snapshot();
    }
}

/// Until 1.6.2 `on_request` ran under the lock of its operation: a snapshot there and a read of
/// the same reader waited on each other for good, with every worker of the runtime.
#[test]
fn every_exporter_hook_may_take_a_snapshot() {
    let (done, finished): (Sender<_>, _) = channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();
        let reads = Arc::new(Reads::default());
        let google = Google {
            token: 200,
            flaky: Some(AtomicBool::new(false)),
        };
        let (op, handle) = operator(google, Config::default().exporter(reads.clone()));
        let _ = reads.0.set(handle.clone());
        let op = op.layer(
            opendal_layer_retry::RetryLayer::new()
                .with_min_delay(Duration::from_millis(1))
                .with_max_delay(Duration::from_millis(2))
                .with_max_times(20)
                .with_notify(handle.retry_notify()),
        );
        rt.block_on(async {
            #[cfg(feature = "opendal-0-60")]
            opendal_executor_tokio::install_default();
            for _ in 0..2 {
                let tasks: Vec<_> = (0..8)
                    .map(|_| {
                        let op = op.clone();
                        tokio::spawn(async move {
                            let r = op.read_with("k").range(0..1000).chunk(50).concurrent(4);
                            assert_eq!(r.await.unwrap().len(), 1000);
                        })
                    })
                    .collect();
                for t in tasks {
                    t.await.unwrap();
                }
            }
        });
        let sent = handle.snapshot().connections.requests;
        let heard = reads.1.each_ref().map(|n| n.load(Ordering::Relaxed));
        done.send((sent, heard)).unwrap();
    });
    let (sent, heard) = finished
        .recv_timeout(Duration::from_secs(120))
        .expect("the hooks and the reads wait on each other");
    assert_eq!(heard, [sent; 3], "each request heard once");
}
