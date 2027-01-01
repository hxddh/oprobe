//! The public API on a `memory://` operator: layer it, use it, read a snapshot, save a profile.

use opendal_core::Operator;
use opendal_core::services::Memory;

fn temp_file(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("oprobe-trace-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("profile.oprobe")
}

fn read_json(path: &std::path::Path) -> serde_json::Value {
    let text = std::fs::read_to_string(path).unwrap();
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn a_memory_operator_reports_its_requests() {
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    assert!(handle.transport_error().is_none());
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    for i in 0..10 {
        op.write(&format!("k{i}"), vec![7u8; 1024]).await.unwrap();
    }
    for i in 0..10 {
        assert_eq!(op.read(&format!("k{i}")).await.unwrap().len(), 1024);
    }
    op.stat("k0").await.unwrap();

    let snap = handle.snapshot();
    let count = |api: &str| {
        snap.apis
            .iter()
            .filter(|a| a.api.label() == api)
            .map(|a| a.count)
            .sum::<u64>()
    };
    assert_eq!(count("PutObject"), 10, "{:?}", snap.apis);
    assert_eq!(count("GetObject"), 10, "{:?}", snap.apis);
    assert_eq!(count("HeadObject"), 1, "{:?}", snap.apis);
    let down: u64 = snap.apis.iter().map(|a| a.bytes_down).sum();
    assert_eq!(down, 10 * 1024);

    // Every call is an operation with its request (design v7 B1).
    assert_eq!(snap.summary.ops, 21);
    let verbs: Vec<&str> = snap.verbs.iter().map(|v| v.verb.as_str()).collect();
    assert_eq!(verbs, ["read.full", "stat", "write"]);
    assert!(snap.verbs.iter().all(|v| v.requests_per_op == 1.0));
    assert_eq!(snap.bytes.logical_read, 10 * 1024);
    assert_eq!(snap.bytes.logical_write, 10 * 1024);

    // The profile holds the aggregates, every operation and every request, linked.
    let path = temp_file("requests");
    handle.save(&path).unwrap();
    let doc = read_json(&path);
    assert_eq!(doc["format"], "oprobe.trace/11");
    assert_eq!(doc["oprobe_trace_version"], env!("CARGO_PKG_VERSION"));
    // The service the layer was applied to (no options, no credentials).
    assert_eq!(doc["service"]["scheme"], "memory");
    // The OpenDAL it was built for.
    let minor = if cfg!(feature = "opendal-0-58") {
        "0.58"
    } else if cfg!(feature = "opendal-0-59") {
        "0.59"
    } else {
        "0.60"
    };
    assert_eq!(doc["service"]["opendal"], minor);
    let reqs = doc["rows"]["reqs"].as_array().unwrap();
    assert_eq!(reqs.len(), 21);
    let ops = doc["rows"]["ops"].as_array().unwrap();
    assert_eq!(ops.len(), 21);
    let ids: std::collections::BTreeSet<u64> =
        ops.iter().map(|o| o["op_id"].as_u64().unwrap()).collect();
    assert!(
        reqs.iter()
            .all(|r| ids.contains(&r["op_id"].as_u64().unwrap()))
    );
    // Keys are hashed, never recorded (docs/privacy.md).
    assert!(
        ops.iter()
            .all(|o| o["key"].as_str().unwrap().starts_with('#')),
        "{ops:#?}"
    );
    assert_eq!(doc["rows"]["sampling"]["seen_requests"], 21);
    let apis = doc["snapshot"]["apis"].as_array().unwrap();
    let total: u64 = apis
        .iter()
        .map(|a| a["requests_count"].as_u64().unwrap())
        .sum();
    assert_eq!(total, 21);

    // Saving moved the rows out of memory: the next profile starts afresh.
    let path = temp_file("again");
    handle.save(&path).unwrap();
    let doc = read_json(&path);
    assert!(doc["rows"]["reqs"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn memory_stays_bounded() {
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default().max_rows(64));
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    op.write("k", vec![1u8; 16]).await.unwrap();
    for _ in 0..2_000 {
        op.stat("k").await.unwrap();
    }
    let snap = handle.snapshot();
    let heads: u64 = snap
        .apis
        .iter()
        .filter(|a| a.api.label() == "HeadObject")
        .map(|a| a.count)
        .sum();
    // Aggregates are exact; rows are capped.
    assert_eq!(heads, 2_000);
    let path = temp_file("bounded");
    handle.save(&path).unwrap();
    let doc = read_json(&path);
    let kept = doc["rows"]["reqs"].as_array().unwrap().len();
    assert!(kept <= 64, "{kept}");
    assert_eq!(doc["rows"]["sampling"]["seen_requests"], 2_001);
}

#[tokio::test]
async fn a_snapshot_saves_without_rows() {
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    op.write("a", "x").await.unwrap();
    let path = temp_file("snapshot");
    handle.snapshot().save(&path).unwrap();
    let doc = read_json(&path);
    assert_eq!(doc["format"], "oprobe.trace/11");
    assert!(doc.get("rows").is_none());
    assert_eq!(doc["snapshot"]["apis"][0]["api"], "PutObject");
}

/// Hourly files are hourly profiles: `save_and_reset` starts a fresh window.
#[tokio::test]
async fn save_and_reset_starts_a_fresh_window() {
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    op.write("a", "x").await.unwrap();
    for _ in 0..3 {
        op.stat("a").await.unwrap();
    }
    let path = temp_file("hour1");
    handle.save_and_reset(&path).unwrap();
    let doc = read_json(&path);
    assert_eq!(doc["snapshot"]["summary"]["ops_count"], 4);
    // The next window holds only what happened since.
    op.stat("a").await.unwrap();
    let snap = handle.snapshot();
    assert_eq!(snap.summary.ops, 1);
    let requests: u64 = snap.apis.iter().map(|a| a.count).sum();
    assert_eq!(requests, 1);
    let path = temp_file("hour2");
    handle.save_and_reset(&path).unwrap();
    let doc = read_json(&path);
    assert_eq!(doc["snapshot"]["summary"]["ops_count"], 1);
    assert_eq!(doc["rows"]["ops"].as_array().unwrap().len(), 1);
}

struct Count(std::sync::atomic::AtomicU64);

impl oprobe_trace::Exporter for Count {
    fn on_request(&self, _r: &oprobe_trace::RequestRecord) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[tokio::test]
async fn the_exporter_hook_sees_every_request() {
    let count = std::sync::Arc::new(Count(Default::default()));
    let (layer, _handle) =
        oprobe_trace::layer(oprobe_trace::Config::default().exporter(count.clone()));
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    op.write("a", "x").await.unwrap();
    op.read("a").await.unwrap();
    assert_eq!(count.0.load(std::sync::atomic::Ordering::Relaxed), 2);
}

#[test]
fn an_invalid_proxy_is_reported_not_fatal() {
    let (_layer, handle) =
        oprobe_trace::layer(oprobe_trace::Config::default().proxy(Some("socks5://x:1")));
    let err = handle
        .transport_error()
        .expect("the transport must refuse the proxy");
    assert!(err.contains("http://"), "{err}");
}

#[tokio::test]
async fn in_process_copy_and_rename_record_requests() {
    let dir = std::env::temp_dir().join(format!("oprobe-trace-fs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let op = Operator::new(opendal_service_fs::Fs::default().root(dir.to_str().unwrap()))
        .unwrap()
        .layer(layer);
    op.write("src", vec![9u8; 512]).await.unwrap();
    op.copy("src", "dst").await.unwrap();
    op.rename("dst", "moved").await.unwrap();
    let snap = handle.snapshot();
    let copies: u64 = snap
        .apis
        .iter()
        .filter(|a| a.api.label() == "CopyObject")
        .map(|a| a.count)
        .sum();
    assert_eq!(copies, 2, "{:?}", snap.apis);
    let copy_verb = snap.verbs.iter().find(|v| v.verb == "copy").unwrap();
    assert_eq!(copy_verb.requests_per_op, 1.0);
    let rename_verb = snap.verbs.iter().find(|v| v.verb == "rename").unwrap();
    assert_eq!(rename_verb.requests_per_op, 1.0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn early_reader_drop_does_not_fabricate_cache_hits() {
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    op.write("k0", vec![1u8; 4096]).await.unwrap();

    // Opening a reader and dropping its stream before reading any bytes issues zero backend
    // GETs, which is NOT a local cache hit when no cache layer is installed.
    let reader = op.reader("k0").await.unwrap();
    let stream = reader.into_bytes_stream(..).await.unwrap();
    drop(stream);

    let snap = handle.snapshot();
    assert!(!snap.cache.enabled, "{:?}", snap.cache);
    assert_eq!(snap.cache.hits, 0);
    assert_eq!(snap.cache.lookups, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cache_layer_isolates_concurrent_hits_and_misses_and_counts_stat() {
    use opendal_core::raw::oio::{self, ReadStreamDyn};
    use opendal_core::raw::*;
    use opendal_core::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Debug, Default)]
    struct TinyCacheLayer {
        entries: Arc<Mutex<HashMap<String, Buffer>>>,
        stats: Arc<Mutex<HashMap<String, Metadata>>>,
    }

    impl Layer for TinyCacheLayer {
        fn apply_service(&self, inner: Servicer) -> Servicer {
            Arc::new(TinyCacheService {
                inner,
                entries: self.entries.clone(),
                stats: self.stats.clone(),
            })
        }
    }

    #[derive(Debug)]
    struct TinyCacheService {
        inner: Servicer,
        entries: Arc<Mutex<HashMap<String, Buffer>>>,
        stats: Arc<Mutex<HashMap<String, Metadata>>>,
    }

    struct MissArgs {
        inner: Servicer,
        ctx: OperationContext,
        path: String,
        args: OpRead,
        entries: Arc<Mutex<HashMap<String, Buffer>>>,
    }

    struct TinyCacheReader {
        hit: Option<Buffer>,
        miss: Option<MissArgs>,
    }

    impl oio::Read for TinyCacheReader {
        async fn open(&self, range: BytesRange) -> Result<(RpRead, Box<dyn ReadStreamDyn>)> {
            if let Some(buf) = &self.hit {
                let bytes = buf.to_bytes();
                let start = range.offset() as usize;
                let end = range
                    .size()
                    .map_or(bytes.len(), |s| (start + s as usize).min(bytes.len()));
                let slice = Buffer::from(bytes.slice(start..end));
                return Ok((RpRead::default(), Box::new(slice) as Box<dyn ReadStreamDyn>));
            }
            let m = self.miss.as_ref().unwrap();
            tokio::task::yield_now().await;
            let reader = m.inner.read(&m.ctx, &m.path, m.args.clone())?;
            let (_rp, mut stream) = reader.open(BytesRange::from(..)).await?;
            let mut chunks = Vec::new();
            loop {
                let b = stream.read_dyn().await?;
                if b.is_empty() {
                    break;
                }
                chunks.push(b.to_bytes());
            }
            let full = Buffer::from(chunks);
            m.entries
                .lock()
                .unwrap()
                .insert(m.path.clone(), full.clone());
            let bytes = full.to_bytes();
            let start = range.offset() as usize;
            let end = range
                .size()
                .map_or(bytes.len(), |s| (start + s as usize).min(bytes.len()));
            let slice = Buffer::from(bytes.slice(start..end));
            Ok((RpRead::default(), Box::new(slice) as Box<dyn ReadStreamDyn>))
        }

        async fn read(&self, range: BytesRange) -> Result<(RpRead, Buffer)> {
            let (rp, mut stream) = self.open(range).await?;
            let mut chunks = Vec::new();
            loop {
                let b = stream.read_dyn().await?;
                if b.is_empty() {
                    break;
                }
                chunks.push(b.to_bytes());
            }
            Ok((rp, Buffer::from(chunks)))
        }
    }

    impl Service for TinyCacheService {
        type Reader = TinyCacheReader;
        type Writer = oio::Writer;
        type Lister = oio::Lister;
        type Deleter = oio::Deleter;
        type Copier = oio::Copier;
        #[cfg(not(feature = "opendal-0-58"))]
        type Composer = oio::Composer;

        fn info(&self) -> ServiceInfo {
            self.inner.info()
        }
        fn capability(&self) -> Capability {
            self.inner.capability()
        }

        #[cfg(feature = "opendal-0-60")]
        fn hints(&self) -> opendal_core::Hints {
            self.inner.hints()
        }
        async fn create_dir(
            &self,
            ctx: &OperationContext,
            path: &str,
            args: OpCreateDir,
        ) -> Result<RpCreateDir> {
            self.inner.create_dir(ctx, path, args).await
        }
        async fn stat(&self, ctx: &OperationContext, path: &str, args: OpStat) -> Result<RpStat> {
            if let Some(meta) = self.stats.lock().unwrap().get(path).cloned() {
                return Ok(RpStat::new(meta));
            }
            let rp = self.inner.stat(ctx, path, args).await?;
            self.stats
                .lock()
                .unwrap()
                .insert(path.to_owned(), rp.clone().into_metadata());
            Ok(rp)
        }
        fn read(&self, ctx: &OperationContext, path: &str, args: OpRead) -> Result<Self::Reader> {
            if let Some(buf) = self.entries.lock().unwrap().get(path).cloned() {
                return Ok(TinyCacheReader {
                    hit: Some(buf),
                    miss: None,
                });
            }
            Ok(TinyCacheReader {
                hit: None,
                miss: Some(MissArgs {
                    inner: self.inner.clone(),
                    ctx: ctx.clone(),
                    path: path.to_owned(),
                    args,
                    entries: self.entries.clone(),
                }),
            })
        }
        fn write(&self, ctx: &OperationContext, path: &str, args: OpWrite) -> Result<Self::Writer> {
            self.inner.write(ctx, path, args)
        }
        fn copy(
            &self,
            ctx: &OperationContext,
            from: &str,
            to: &str,
            args: OpCopy,
            #[cfg(feature = "opendal-0-58")] opts: OpCopier,
        ) -> Result<Self::Copier> {
            #[cfg(feature = "opendal-0-58")]
            return self.inner.copy(ctx, from, to, args, opts);
            #[cfg(not(feature = "opendal-0-58"))]
            self.inner.copy(ctx, from, to, args)
        }
        #[cfg(not(feature = "opendal-0-58"))]
        fn compose(
            &self,
            ctx: &OperationContext,
            to: &str,
            args: OpCompose,
        ) -> Result<Self::Composer> {
            self.inner.compose(ctx, to, args)
        }
        async fn rename(
            &self,
            ctx: &OperationContext,
            from: &str,
            to: &str,
            args: OpRename,
        ) -> Result<RpRename> {
            self.inner.rename(ctx, from, to, args).await
        }
        #[cfg(not(feature = "opendal-0-58"))]
        async fn restore(
            &self,
            ctx: &OperationContext,
            path: &str,
            args: OpRestore,
        ) -> Result<RpRestore> {
            self.inner.restore(ctx, path, args).await
        }
        fn delete(&self, ctx: &OperationContext) -> Result<Self::Deleter> {
            self.inner.delete(ctx)
        }
        fn list(&self, ctx: &OperationContext, path: &str, args: OpList) -> Result<Self::Lister> {
            self.inner.list(ctx, path, args)
        }
        async fn presign(
            &self,
            ctx: &OperationContext,
            path: &str,
            args: OpPresign,
        ) -> Result<RpPresign> {
            self.inner.presign(ctx, path, args).await
        }
    }

    let (trace_layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let cache = TinyCacheLayer::default();
    let op = Operator::new(Memory::default())
        .unwrap()
        .layer(trace_layer)
        .layer(cache)
        .layer(handle.cache_layer());

    for i in 0..8 {
        op.write(&format!("obj-{i}"), vec![42u8; 256])
            .await
            .unwrap();
    }
    // Prime obj-0 in cache (1 read miss + 1 stat miss).
    assert_eq!(op.read("obj-0").await.unwrap().len(), 256);
    assert_eq!(op.stat("obj-0").await.unwrap().content_length(), 256);

    // Concurrently run 16 cached reads on obj-0, 7 uncached reads on obj-1..7, and 4 cached stats on obj-0.
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let op = op.clone();
        tasks.push(tokio::spawn(async move {
            assert_eq!(op.read("obj-0").await.unwrap().len(), 256);
        }));
    }
    for i in 1..8 {
        let op = op.clone();
        tasks.push(tokio::spawn(async move {
            assert_eq!(op.read(&format!("obj-{i}")).await.unwrap().len(), 256);
        }));
    }
    for _ in 0..4 {
        let op = op.clone();
        tasks.push(tokio::spawn(async move {
            assert_eq!(op.stat("obj-0").await.unwrap().content_length(), 256);
        }));
    }
    // Plus 1 uncached stat.
    op.write("stat-only", vec![1u8; 64]).await.unwrap();
    assert_eq!(op.stat("stat-only").await.unwrap().content_length(), 64);

    for t in tasks {
        t.await.unwrap();
    }

    let snap = handle.snapshot();
    assert!(snap.cache.enabled);
    // Misses: 1 (prime read obj-0) + 1 (prime stat obj-0) + 7 (obj-1..7) + 1 (stat-only) = 10
    // Hits: 16 (read obj-0) + 4 (stat obj-0) = 20
    // Lookups: 10 + 20 = 30
    assert_eq!(snap.cache.hits, 20, "{:?}", snap.cache);
    assert_eq!(snap.cache.lookups, 30, "{:?}", snap.cache);
    // Operations include both cache hits and cache misses + writes (9 writes + 24 reads + 6 stats = 39).
    assert_eq!(snap.summary.ops, 39, "{:?}", snap.summary);

    let path = temp_file("cache-concurrent");
    handle.save(&path).unwrap();
    let doc = read_json(&path);
    let reqs = doc["rows"]["reqs"].as_array().unwrap();
    assert!(
        reqs.iter().all(|r| r["op_id"].as_u64().unwrap() != 0),
        "{reqs:#?}"
    );
}

/// 13.0: every operation started in `label` carries it, in its row and in the aggregates; one
/// outside carries none, and a spawned task is labelled by itself.
#[tokio::test]
async fn operations_carry_the_label_of_what_the_application_was_doing() {
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    op.write("a", vec![1u8; 8]).await.unwrap();
    oprobe_trace::label("query", async {
        op.read("a").await.unwrap();
        oprobe_trace::label("compaction".to_owned(), op.read("a"))
            .await
            .unwrap();
        let op = op.clone();
        tokio::spawn(oprobe_trace::label("x".repeat(100), async move {
            op.stat("a").await.unwrap();
        }))
        .await
        .unwrap();
    })
    .await;
    for i in 0..70 {
        oprobe_trace::label(format!("n{i}"), op.stat("a"))
            .await
            .unwrap();
    }
    let path = temp_file("labels");
    handle.save(&path).unwrap();
    let doc = read_json(&path);
    let label = |i: usize| doc["rows"]["ops"][i]["label"].as_str().map(str::to_owned);
    let mut got: Vec<_> = (0..4).map(label).collect();
    got.sort();
    assert_eq!(
        got,
        [
            None,
            Some("compaction".into()),
            Some("query".into()),
            Some("x".repeat(64))
        ]
    );
    let slices = doc["snapshot"]["dimensions"]["labels"].as_array().unwrap();
    assert_eq!(slices.len(), 65);
    let other = slices.last().unwrap();
    assert_eq!(
        (other["key"].as_str(), other["ops_count"].as_u64()),
        (Some("(other)"), Some(9))
    );
}

mod host_transport {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use opendal_core::raw::{Layer, Servicer};
    use opendal_core::{
        Buffer, HttpBody, HttpTransport, HttpTransporter, OperationContext, Operator, Result,
    };

    /// The application's own HTTP client: it answers itself (no network) and counts.
    struct HostClient(Arc<AtomicUsize>);

    impl HttpTransport for HostClient {
        async fn fetch(&self, _: http::Request<Buffer>) -> Result<http::Response<HttpBody>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            let body = futures::stream::iter([Ok(Buffer::from("hello"))]);
            Ok(http::Response::builder()
                .status(200)
                .header("content-length", "5")
                .body(HttpBody::new(body, Some(5)))
                .unwrap())
        }
    }

    /// What `ConcurrentLimitLayer::with_http_concurrent_limit` does to the context: it wraps
    /// the transport the layers before it left (here it only counts).
    #[derive(Debug)]
    struct Gate(Arc<AtomicUsize>);

    struct Gated {
        inner: HttpTransporter,
        passed: Arc<AtomicUsize>,
    }

    impl HttpTransport for Gated {
        async fn fetch(&self, req: http::Request<Buffer>) -> Result<http::Response<HttpBody>> {
            self.passed.fetch_add(1, Ordering::Relaxed);
            self.inner.fetch(req).await
        }
    }

    impl Layer for Gate {
        fn apply_context(&self, _: Servicer, inner: OperationContext) -> OperationContext {
            let gated = Gated {
                inner: inner.http_transport().clone(),
                passed: self.0.clone(),
            };
            inner.with_http_transport(HttpTransporter::new(gated))
        }
    }

    /// An operator with its own client and an HTTP gate added *before* the trace layer.
    fn operator(trace: oprobe_trace::TraceLayer) -> (Operator, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let (client, gate) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        // Port 1 on loopback: nothing listens, so a request that leaves the host's client
        // fails at once instead of reaching anything.
        let service = opendal_service_http::Http::default().endpoint("http://127.0.0.1:1");
        let context = OperationContext::new()
            .with_http_transport(HttpTransporter::new(HostClient(client.clone())));
        let op = Operator::new(service)
            .unwrap()
            .with_context(context)
            .layer(Gate(gate.clone()))
            .layer(trace);
        (op, client, gate)
    }

    /// `Config::keep_http_transport`: the application's client and the limiter beneath the
    /// trace layer carry every request, and the layer still records them (9.1 had no way to
    /// keep them: the layer always installed its own client in their place).
    #[tokio::test]
    async fn keep_http_transport_leaves_the_hosts_client_and_inner_limiters_in_charge() {
        let cfg = oprobe_trace::Config::default().keep_http_transport(true);
        let (trace, handle) = oprobe_trace::layer(cfg);
        assert!(handle.transport_error().is_none());
        assert_eq!(
            format!("{trace:?}"),
            r#"TraceLayer { http_transport: "the installed transport, observed", .. }"#
        );
        let (op, client, gate) = operator(trace);
        for _ in 0..3 {
            assert_eq!(op.read("k").await.unwrap().to_vec(), b"hello");
        }
        let snap = handle.snapshot();
        let requests: u64 = snap.apis.iter().map(|a| a.count).sum();
        assert!(requests >= 3, "{:?}", snap.apis);
        // Every request went through the gate and the host's client, and was recorded.
        assert_eq!(gate.load(Ordering::Relaxed) as u64, requests);
        assert_eq!(client.load(Ordering::Relaxed) as u64, requests);
        let down: u64 = snap.apis.iter().map(|a| a.bytes_down).sum();
        assert_eq!(down, 5 * requests);
        assert_eq!(snap.summary.ops, 3);
        assert_eq!(snap.resilience.network_errors, 0, "{:?}", snap.resilience);
        // The connections are the host client's own business: none is reported dialed, and
        // none reused either. What nobody observed is not a number (9.2 counted every answered
        // request as warm: "100 % reused").
        let c = &snap.connections;
        assert_eq!(
            (c.dialed, c.reused_requests, c.reuse_ratio),
            (0, 0, 0.0),
            "{c:?}"
        );
        assert_eq!(c.http1_requests + c.http2_requests, requests, "{c:?}");
        assert!(!c.observed(), "{c:?}");
        assert!(
            snap.apis.iter().all(|a| a.reused_ratio == 0.0),
            "{:?}",
            snap.apis
        );

        // The file says whose client carried the requests, and does not describe the
        // instrumented client it did not use (9.2 wrote that client's `http_version` and
        // `keep_alive`).
        let path = super::temp_file("keep-transport");
        handle.save(&path).unwrap();
        let doc = super::read_json(&path);
        let service = doc["service"].as_object().unwrap();
        assert_eq!(service["http_transport"], "installed", "{service:?}");
        assert!(!service.contains_key("http_version"), "{service:?}");
        assert!(!service.contains_key("keep_alive"), "{service:?}");
        let reqs = doc["rows"]["reqs"].as_array().unwrap();
        assert_eq!(reqs.len() as u64, requests);
        assert!(reqs.iter().all(|r| r["conn_id"] == 0), "{reqs:#?}");
    }

    /// The default is the opposite, and says so: the layer's instrumented client replaces
    /// whatever transport the operator had, so neither the host's client nor a limiter added
    /// before the layer sees a request (docs/embedding.md: add the trace layer first).
    #[tokio::test]
    async fn by_default_the_instrumented_client_replaces_the_installed_transport() {
        let cfg = oprobe_trace::Config::default().https(false).proxy(None);
        let (trace, handle) = oprobe_trace::layer(cfg);
        assert_eq!(
            format!("{trace:?}"),
            r#"TraceLayer { http_transport: "replaced by the instrumented client", .. }"#
        );
        let (op, client, gate) = operator(trace);
        assert!(op.read("k").await.is_err());
        assert_eq!(client.load(Ordering::Relaxed), 0);
        assert_eq!(gate.load(Ordering::Relaxed), 0);
        let snap = handle.snapshot();
        assert!(snap.resilience.network_errors >= 1);
        assert!(snap.connections.observed(), "{:?}", snap.connections);
        // The file describes the instrumented client, as every 9.x file does.
        let path = super::temp_file("own-transport");
        handle.save(&path).unwrap();
        let service = super::read_json(&path)["service"].clone();
        assert_eq!(service["http_version"], "auto", "{service}");
        assert_eq!(service["keep_alive"], true, "{service}");
        assert!(service.get("http_transport").is_none(), "{service}");
    }
}

/// T2: a save that cannot be written loses nothing. 9.3.3 reset the window and took the rows
/// before it wrote, so `save_and_reset` to a missing directory returned the error with the
/// period gone.
#[tokio::test]
async fn a_failed_save_keeps_what_it_was_saving() {
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    op.write("a", "x").await.unwrap();
    op.stat("a").await.unwrap();
    let nowhere = std::env::temp_dir()
        .join(format!("oprobe-trace-missing-{}", std::process::id()))
        .join("p.oprobe");
    assert!(handle.save_and_reset(&nowhere).is_err());
    assert!(handle.save(&nowhere).is_err());
    // A destination that is a directory: 9.3.4 found out at the final rename, after the
    // window was reset.
    let dir = temp_file("a-directory");
    std::fs::create_dir_all(&dir).unwrap();
    assert!(handle.save_and_reset(&dir).is_err());
    assert!(handle.save(&dir).is_err());
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "nothing left inside"
    );
    assert_eq!(handle.snapshot().summary.ops, 2, "the window was kept");
    let path = temp_file("after-failure");
    handle.save_and_reset(&path).unwrap();
    let doc = read_json(&path);
    assert_eq!(doc["snapshot"]["summary"]["ops_count"], 2);
    assert_eq!(
        doc["rows"]["ops"].as_array().unwrap().len(),
        2,
        "the rows were kept"
    );
}

/// v11.2 review: the directory of a save is synced after the rename, and a directory one may
/// write but not read (mode 0300) cannot be opened for it: `save_and_reset` returned that error
/// with the file written and the window reset. Root may open any directory, so as root the
/// save runs in a child process that gives its privileges up.
#[cfg(target_os = "linux")]
#[test]
fn a_save_into_an_unreadable_directory_succeeds() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    const DIR: &str = "OPROBE_TRACE_TEST_UNREADABLE_DIR";
    const NOBODY: libc::uid_t = 65_534;
    let save = |dir: &std::path::Path| {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o300)).unwrap();
        assert!(
            std::fs::File::open(dir).is_err(),
            "the directory is unreadable"
        );
        let path = dir.join("p.oprobe");
        let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
        let op = Operator::new(Memory::default()).unwrap().layer(layer);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async { op.write("a", "x").await.unwrap() });
        let saved = handle.save_and_reset(&path);
        assert!(path.exists(), "the file was written: {saved:?}");
        saved.unwrap();
        assert_eq!(handle.snapshot().summary.ops, 0);
    };
    if let Some(dir) = std::env::var_os(DIR) {
        // SAFETY: plain libc calls.
        let dropped = unsafe {
            libc::setgroups(0, std::ptr::null()) == 0
                && libc::setgid(NOBODY) == 0
                && libc::setuid(NOBODY) == 0
        };
        assert!(dropped, "{}", std::io::Error::last_os_error());
        return save(std::path::Path::new(&dir));
    }
    let dir = temp_file("unreadable").parent().unwrap().to_path_buf();
    if std::fs::metadata(&dir).unwrap().uid() == 0 {
        std::os::unix::fs::chown(&dir, Some(NOBODY), Some(NOBODY)).unwrap();
        let o = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_save_into_an_unreadable_directory_succeeds"])
            .env(DIR, &dir)
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(o.status.success(), "{out}");
        assert!(out.contains("1 passed"), "the child ran the test: {out}");
    } else {
        save(&dir);
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// v11.2 review: a full hot-key table dropped every key tied at the median, so with keys used
/// equally often it was emptied, and the keys used most had to be found again from nothing.
#[tokio::test]
async fn a_full_hot_key_table_keeps_half_of_its_keys() {
    const TABLE: usize = 8192;
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    for i in 0..=TABLE {
        op.write(&format!("k{i}"), "x").await.unwrap();
    }
    let dims = handle.snapshot().dimensions.unwrap();
    assert_eq!(dims.untracked_keys_count, TABLE as u64 / 2);
    assert_eq!(dims.hot_keys.len(), 20, "{:?}", dims.hot_keys);
}

/// T3: concurrent saves to one path each write a whole file. 9.3.3 wrote every save through
/// `<path>.tmp`, and two at once interleaved into files that did not parse.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_saves_to_one_path_write_whole_files() {
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    for i in 0..200 {
        op.write(&format!("k{i}"), vec![1u8; 64]).await.unwrap();
    }
    let path = temp_file("concurrent");
    let handle = std::sync::Arc::new(handle);
    for _ in 0..50 {
        let savers: Vec<_> = (0..2)
            .map(|_| {
                let (h, p) = (handle.clone(), path.clone());
                std::thread::spawn(move || h.save(&p))
            })
            .collect();
        for s in savers {
            s.join().unwrap().unwrap();
        }
        let text = std::fs::read_to_string(&path).unwrap();
        serde_json::from_str::<serde_json::Value>(&text).expect("a whole file");
    }
    let dir = path.parent().unwrap();
    let left: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(left.len(), 1, "no temporary file is left: {left:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A trace says whether its retries were linked (9.4). Without `retry_notify` every attempt is
/// an operation and `retries_count` stays 0 whatever was retried; 9.3 wrote the same 0 for
/// "no retries" and for "retries not linked".
#[tokio::test]
async fn a_trace_says_whether_its_retries_were_linked() {
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    op.write("a", "x").await.unwrap();
    assert_eq!(
        serde_json::to_value(handle.snapshot().resilience.retry_linking).unwrap(),
        "unlinked"
    );
    let path = temp_file("unlinked");
    handle.save(&path).unwrap();
    let doc = read_json(&path);
    assert_eq!(doc["snapshot"]["resilience"]["retry_linking"], "unlinked");

    let _notify = handle.retry_notify();
    assert_eq!(
        serde_json::to_value(handle.snapshot().resilience.retry_linking).unwrap(),
        "linked"
    );
}

/// 9.7 T2: an error's text names the key (OpenDAL's `path` context); the file never holds a key.
#[tokio::test]
async fn an_error_never_puts_its_key_in_the_file() {
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    assert!(op.stat("tenant-acme/private/salaries.csv").await.is_err());
    assert!(op.read("tenant-acme/private/payroll.csv").await.is_err());
    let path = temp_file("error-key");
    handle.save(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    for key in [
        "private/salaries.csv",
        "private/payroll.csv",
        "salaries",
        "payroll",
    ] {
        assert!(!text.contains(key), "`{key}` is in the file");
    }
}

/// 9.8 T1/T2: no key reaches the saved file: not `rename`'s source (OpenDAL's error context
/// names both paths), and not a key a host transport's error quotes in a URL its own way.
#[tokio::test]
async fn no_path_an_operation_names_reaches_the_file() {
    let dir = std::env::temp_dir().join(format!("oprobe-trace-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let op = Operator::new(opendal_service_fs::Fs::default().root(dir.to_str().unwrap()))
        .unwrap()
        .layer(layer);
    assert!(
        op.rename("tenant-acme/salary-src.csv", "dst/rename-target.csv")
            .await
            .is_err()
    );
    let path = temp_file("rename-keys");
    handle.save(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(text.contains("at rename"), "the error text is kept");
    for key in ["salary-src", "rename-target"] {
        assert!(!text.contains(key), "{key} in the file");
    }

    opendal_http_transport_reqwest::install_default();
    let (layer, handle) =
        oprobe_trace::layer(oprobe_trace::Config::default().keep_http_transport(true));
    let op = Operator::new(opendal_service_http::Http::default().endpoint("http://127.0.0.1:9"))
        .unwrap()
        .layer(layer);
    assert!(op.stat("reports/payroll (final).csv").await.is_err());
    let path = temp_file("url-keys");
    handle.save(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    assert!(text.contains("send http request"), "the error text is kept");
    assert!(!text.contains("payroll"), "the key in the file");
}

/// The recorded workload: each operation once, in order, with what it asked for; keys are
/// numbers; a save that starts a fresh window starts a fresh log.
#[tokio::test]
async fn a_recorded_workload_says_what_was_asked_for() {
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default().record_workload(100));
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    op.write("dir/first", vec![7u8; 1000]).await.unwrap();
    let setup = temp_file("workload-setup");
    handle.save_and_reset(&setup).unwrap();
    assert_eq!(
        read_json(&setup)["workload"]["ops"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    op.write("dir/second", vec![7u8; 500]).await.unwrap();
    op.read("dir/first").await.unwrap();
    op.read_with("dir/first").range(10..30).await.unwrap();
    let chunked = op.reader_with("dir/first").chunk(100);
    chunked.await.unwrap().read(200..700).await.unwrap();
    // OpenDAL merges ranges closer than its gap above the layer: what it asks for is recorded.
    let r = op.reader_with("dir/second").gap(10).await.unwrap();
    r.fetch(vec![0..5, 400..410]).await.unwrap();
    op.stat("dir/first").await.unwrap();
    assert!(op.stat("dir/missing").await.is_err());
    let path = temp_file("workload");
    handle.save(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("dir/first"));
    let doc = read_json(&path);
    let ops = doc["workload"]["ops"].as_array().unwrap();
    let seen: Vec<_> = ops
        .iter()
        .map(|o| {
            (
                o["verb"].as_str().unwrap(),
                o["key"].as_u64().unwrap(),
                o["bytes"].as_u64().unwrap_or(0),
                o["ranges"].to_string(),
            )
        })
        .collect();
    let none = || "null".to_owned();
    assert_eq!(seen[0], ("write", 0, 500, none()));
    assert_eq!((seen[1].0, seen[1].1, seen[1].2), ("read.full", 1, 1000));
    assert_eq!(seen[2], ("read.range", 1, 20, "[[10,20]]".into()));
    assert_eq!(seen[3], ("read.range", 1, 500, "[[200,500]]".into()));
    assert_eq!(seen[4], ("read.range", 0, 15, "[[0,5],[400,10]]".into()));
    assert_eq!(seen[5], ("stat", 1, 0, none()));
    assert_eq!((seen[6].0, seen[6].1), ("stat", 2));
    assert_eq!(ops[6]["error"], "not_found");
    assert_eq!(seen.len(), 7);
}

/// #73 review: an operation still running at the save is not in the log, so the log is
/// complete only up to its start. A replay of what came after would be of the fast ones alone.
#[tokio::test]
async fn a_recorded_workload_ends_where_an_unfinished_operation_starts() {
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default().record_workload(100));
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    let ms = std::time::Duration::from_millis;
    op.write("a", vec![7u8; 10]).await.unwrap();
    tokio::time::sleep(ms(20)).await;
    let mut slow = op.writer("slow").await.unwrap();
    slow.write(vec![7u8; 10]).await.unwrap();
    tokio::time::sleep(ms(20)).await;
    op.stat("a").await.unwrap();
    let path = temp_file("workload-unfinished");
    handle.save(&path).unwrap();
    let w = &read_json(&path)["workload"];
    assert_eq!(w["unfinished_count"], 1);
    assert_eq!(w["ops"].as_array().unwrap().len(), 1, "{w}");
    let at = w["complete_us"].as_u64().unwrap();
    assert!((20_000..).contains(&at), "{at}");
    slow.close().await.unwrap();
    let path = temp_file("workload-finished");
    handle.save(&path).unwrap();
    let w = &read_json(&path)["workload"];
    assert_eq!(w["unfinished_count"], 0);
    assert_eq!(w["ops"].as_array().unwrap().len(), 3, "{w}");
}

/// The stall watch ticks on a timer, and a runtime without timers panics on one: an application
/// that only needs IO (or nothing) of Tokio must not see it.
#[test]
fn a_runtime_without_timers_runs_the_layer() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static HIT: AtomicBool = AtomicBool::new(false);
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        if p.to_string().contains("timers are disabled") {
            HIT.store(true, Ordering::SeqCst);
        }
        before(p);
    }));
    let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let op = Operator::new(Memory::default()).unwrap().layer(layer);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()
        .unwrap();
    rt.block_on(async {
        op.write("a", "x").await.unwrap();
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    });
    assert!(!HIT.load(Ordering::SeqCst));
    assert_eq!(handle.snapshot().summary.ops, 1);
}

/// 15.0: OpenDAL reads concurrent ranges on tasks of its own, which carry no label, and lets go
/// of the reader after the application has the bytes.
#[tokio::test(flavor = "multi_thread")]
async fn ranges_opendal_reads_on_its_own_tasks_count_in_the_unit() {
    let cfg = oprobe_trace::Config::default().record_workload(1_000);
    let (trace, handle) = oprobe_trace::layer(cfg);
    let op = Operator::new(Memory::default()).unwrap().layer(trace);
    op.write("a", vec![0u8; 1 << 20]).await.unwrap();
    for _ in 0..50 {
        let op = op.clone();
        let fetched = oprobe_trace::label("scan", async move {
            op.stat("a").await.unwrap();
            let r = op.reader("a").await.unwrap();
            // What `concurrent` does with the executor of an application's operator.
            let reads: Vec<_> = (0..4u64)
                .map(|i| (r.clone(), i * 200_000..i * 200_000 + 1_000))
                .map(|(r, range)| tokio::spawn(async move { r.read(range).await.unwrap() }))
                .collect();
            for x in reads {
                x.await.unwrap();
            }
        });
        fetched.await;
    }
    let s = handle.snapshot();
    let u = &s.units[0];
    assert_eq!((u.units_count, u.ops_per_unit), (50, 5.0), "{u:?}");
}

/// 17.0: an operator built from OpenDAL's string configuration carries the layer in that
/// configuration, and the same text declares how it is built.
#[cfg(feature = "opendal-0-60")]
#[tokio::test]
async fn a_string_configuration_places_the_layer_and_declares_the_operator() {
    let uri = "memory://?layers=oprobe_trace,retry&layer.retry.max_times=5&token=do-not-write";
    let handle = oprobe_trace::register(oprobe_trace::Config::default().declare_uri(uri));
    let op = Operator::from_uri(uri).unwrap();
    op.write("a", vec![0u8; 64]).await.unwrap();
    op.stat("a").await.unwrap();

    let path = temp_file("string-config");
    handle.save(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("do-not-write"));
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["rows"]["ops"].as_array().unwrap().len(), 2);
    let declared = doc["service"]["declared"].to_string();
    assert!(
        declared.contains(r#"["layers.retry.max_times","5"]"#),
        "{declared}"
    );
}

/// 15.0: each call of `label` is a unit of work, measured whole: what it did, how much of it
/// waited in line, and its operations in the recorded workload.
#[tokio::test]
async fn each_call_of_label_is_a_unit_of_work() {
    use std::time::Duration;
    let cfg = oprobe_trace::Config::default()
        .record_workload(1_000)
        .declare("layers.retry.max_times", 5)
        .declare("options.secret_access_key", "do-not-write");
    let (trace, handle) = oprobe_trace::layer(cfg);
    let op = Operator::new(Memory::default()).unwrap().layer(trace);
    op.write("a", vec![0u8; 64]).await.unwrap();
    let scan = || {
        let op = op.clone();
        oprobe_trace::label("scan", async move {
            op.stat("a").await.unwrap();
            for _ in 0..3 {
                op.read_with("a").range(0..8).await.unwrap();
            }
            let other = op.clone();
            let task = async move { other.read("a").await.unwrap() };
            tokio::spawn(oprobe_trace::same_label(task)).await.unwrap();
            oprobe_trace::label("footer", async { op.stat("a").await.unwrap() }).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        })
    };
    for _ in 0..4 {
        scan().await;
    }
    let cut = tokio::time::timeout(Duration::from_millis(5), scan()).await;
    assert!(cut.is_err());
    // No storage, no unit; and one that never ran is none either.
    oprobe_trace::label("idle", async {}).await;
    drop(scan());

    let path = temp_file("units");
    handle.save(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    let units = doc["snapshot"]["units"].as_array().unwrap();
    assert_eq!(units.len(), 2, "{units:?}");
    let (scan, footer) = (&units[0], &units[1]);
    assert_eq!(scan["label"], "scan");
    assert_eq!(
        (&scan["units_count"], &scan["cancelled_count"]),
        (&4.into(), &1.into())
    );
    assert_eq!(scan["ops_per_unit_mean"], 6.0, "the inner label's too");
    assert_eq!(scan["round_trips_per_unit_mean"], 6.0);
    assert_eq!(scan["waiting_reads_per_unit_mean"], 3.0);
    assert!(scan["p50_ms"].as_f64().unwrap() >= 20.0);
    assert!(
        scan["storage_ratio"].as_f64().unwrap() < 0.5,
        "it slept: {scan}"
    );
    let steps = scan["example"]["steps"].as_array().unwrap();
    assert_eq!((steps.len(), &steps[0]["verb"]), (6, &"stat".into()));
    assert_eq!(
        (&footer["label"], &footer["ops_per_unit_mean"]),
        (&"footer".into(), &1.0.into())
    );
    assert_eq!(footer["units_count"], 5, "it ended before the scan was cut");
    assert_eq!(doc["rows"]["units"].as_array().unwrap().len(), 9);

    let log = &doc["workload"];
    assert_eq!(
        log["units"].as_array().unwrap().len(),
        4,
        "whole, outermost ones"
    );
    let of = |u: u64| {
        let ops = log["ops"].as_array().unwrap();
        ops.iter().filter(|o| o["unit"] == u).count()
    };
    assert_eq!([of(0), of(1), of(2), of(3)], [6; 4]);
    assert!(!text.contains("do-not-write"));
    let declared = &doc["service"]["declared"];
    assert_eq!(
        declared[0],
        serde_json::json!(["layers.retry.max_times", "5"])
    );
    assert_eq!(
        declared[1],
        serde_json::json!(["options.secret_access_key", ""])
    );
    let _ = std::fs::remove_file(&path);
}

/// 1.6.0 read an in-process stream to its end before it returned it: a traced `fs` operator held
/// every file it streamed in memory, and a stream dropped early had read it all.
#[tokio::test]
async fn a_streamed_file_is_read_as_the_application_reads_it() {
    use futures::StreamExt;
    let dir = std::env::temp_dir().join(format!("oprobe-stream-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let size = 32u64 << 20;
    std::fs::File::create(dir.join("big"))
        .unwrap()
        .set_len(size)
        .unwrap();
    let (trace, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
    let fs = opendal_service_fs::Fs::default().root(dir.to_str().unwrap());
    let op = Operator::new(fs).unwrap().layer(trace);
    let r = op.reader("big").await.unwrap();
    let mut s = r.clone().into_stream(..).await.unwrap();
    let first = s.next().await.unwrap().unwrap();
    assert!((first.len() as u64) < size, "{} bytes at once", first.len());
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    drop(s);
    let mut s = r.into_stream(..).await.unwrap();
    while let Some(b) = s.next().await {
        b.unwrap();
    }
    drop(s);
    let snap = handle.snapshot();
    let get = &snap.apis[0];
    assert_eq!(get.count, 2, "{get:?}");
    // What was read, and the time reading took: not the application's 100 ms between reads.
    let read = get.bytes_down;
    assert!(
        read >= size + first.len() as u64 && read < 2 * size,
        "{read}"
    );
    assert!(get.stages.total.p50 < 100.0, "{:?}", get.stages.total);
    std::fs::remove_dir_all(&dir).unwrap();
}
