//! Building the measured operator from an [`OperatorSpec`]: the service (through oprobe's
//! instrumented `HttpFetch`) and the spec's layer stack, applied innermost first in the one
//! order oprobe stacks layers in ([`super::diff::LAYER_ORDER`]).

use std::time::Duration;

use anyhow::{Context, Result};
use opendal::Operator;
use opendal::layers::{
    AimdLayer, CacheLayer, ConcurrentLimitLayer, RetryLayer, TailCutLayer, ThrottleLayer,
    TimeoutLayer,
};
use opendal::services::{Foyer, FoyerKey, FoyerValue};

use super::diff::{LAYER_ORDER, UNLIMITED_OPERATIONS};
use super::*;
use crate::config::TargetSpec;
use crate::trace::OpScope;

impl OperatorSpec {
    /// The service target of this spec (URL and options; not yet normalized).
    pub(crate) fn target_spec(&self) -> TargetSpec {
        TargetSpec {
            url: Some(self.url.clone()),
            scheme: String::new(),
            options: self.options.clone(),
            insecure: self.http.insecure,
            ca_cert: self.http.ca_cert.clone(),
            proxy: self.http.proxy.clone(),
        }
    }

    /// The service target, normalized (the URL's options merged, required options checked).
    pub fn target(&self) -> Result<TargetSpec> {
        self.target_spec().normalized()
    }
}

/// A layer parameter's value, as passed to the OpenDAL builder.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Arg {
    Count(usize),
    F32(f32),
    F64(f64),
    /// A builder switch without an argument (`with_jitter()`).
    Switch(bool),
    Time(Duration),
    Bytes(u64),
}

/// OpenDAL's own value for a parameter when its builder method is not called.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum OpendalDefault {
    /// A constructor argument: always spelled out.
    Ctor,
    /// Not applied unless the method is called.
    Unset,
    /// This value.
    Value(Arg),
}

/// One applied layer parameter: the builder method that sets it, the value oprobe applies and
/// OpenDAL's default for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Param {
    pub method: &'static str,
    pub value: Arg,
    pub opendal_default: OpendalDefault,
}

impl Param {
    fn ctor(method: &'static str, value: Arg) -> Self {
        Self {
            method,
            value,
            opendal_default: OpendalDefault::Ctor,
        }
    }

    fn with(method: &'static str, value: Arg, default: Arg) -> Self {
        Self {
            method,
            value,
            opendal_default: OpendalDefault::Value(default),
        }
    }

    /// Whether generated code must call the method for the layer to behave as measured.
    pub(crate) fn spelled(&self) -> bool {
        match self.opendal_default {
            OpendalDefault::Ctor | OpendalDefault::Unset => true,
            OpendalDefault::Value(d) => d != self.value,
        }
    }
}

/// Every parameter oprobe applies to layer `name` of `s` (`None`: not in the stack). Both the
/// measured operator ([`apply_layers`]) and the generated code ([`super::diff`]) are made from
/// this list, so what is measured is what is emitted.
///
/// The OpenDAL defaults are those of OpenDAL 0.60.0.
pub(crate) fn layer_params(s: &OperatorSpec, name: &str) -> Option<Vec<Param>> {
    use Arg::*;
    let l = &s.layers;
    let secs = |n| Time(Duration::from_secs(n));
    Some(match name {
        "throttle" => {
            let t = l.throttle.as_ref()?;
            vec![
                Param::ctor("bandwidth", Bytes(t.bandwidth.0.min(u64::from(u32::MAX)))),
                Param::ctor("burst", Bytes(t.burst.0.min(u64::from(u32::MAX)))),
            ]
        }
        "concurrent_limit" => {
            let c = l.concurrent_limit.as_ref()?;
            let mut v = vec![Param::ctor(
                "permits",
                Count(c.operations.unwrap_or(UNLIMITED_OPERATIONS)),
            )];
            if let Some(h) = c.http {
                v.push(Param {
                    method: "with_http_concurrent_limit",
                    value: Count(h),
                    opendal_default: OpendalDefault::Unset,
                });
            }
            v
        }
        "timeout" => {
            let t = l.timeout.as_ref()?;
            vec![
                Param::with("with_timeout", Time(t.op.get()), secs(60)),
                Param::with("with_io_timeout", Time(t.io.get()), secs(10)),
            ]
        }
        "tail_cut" => {
            let p = l.tail_cut.as_ref()?.params(s.call_timeout());
            vec![
                Param::with("percentile", Count(usize::from(p.percentile)), Count(95)),
                Param::with("safety_factor", F64(p.safety_factor), F64(1.3)),
                Param::with("min_samples", Count(p.min_samples), Count(200)),
                Param::with(
                    "min_deadline",
                    Time(p.min_deadline),
                    Time(Duration::from_millis(500)),
                ),
                Param::with("max_deadline", Time(p.max_deadline), secs(30)),
                Param::with("window", Time(p.window), secs(60)),
            ]
        }
        "retry" => {
            let r = l.retry.as_ref()?;
            vec![
                Param::with("with_jitter", Switch(r.jitter), Switch(false)),
                Param::with("with_max_times", Count(r.max_times), Count(3)),
                Param::with("with_min_delay", Time(r.min_delay.get()), secs(1)),
                Param::with("with_max_delay", Time(r.max_delay.get()), secs(60)),
                Param::with("with_factor", F32(r.factor), F32(2.0)),
            ]
        }
        "cache" => {
            let c = l.cache.as_ref()?;
            vec![Param::ctor("memory", Bytes(c.memory.0))]
        }
        "aimd" => {
            let a = l.aimd.as_ref()?;
            vec![
                Param::with("max_rate", F64(a.max_rate), F64(5000.0)),
                Param::with("min_rate", F64(a.min_rate), F64(1.0)),
                Param::with("additive_increment", F64(a.additive_increment), F64(300.0)),
                Param::with("burst", Count(a.burst as usize), Count(100)),
            ]
        }
        _ => return None,
    })
}

fn count(p: &[Param], method: &str) -> Option<usize> {
    p.iter()
        .find(|x| x.method == method)
        .and_then(|x| match x.value {
            Arg::Count(n) => Some(n),
            _ => None,
        })
}

fn bytes(p: &[Param], method: &str) -> u64 {
    p.iter()
        .find(|x| x.method == method)
        .and_then(|x| match x.value {
            Arg::Bytes(n) => Some(n),
            _ => None,
        })
        .unwrap_or_default()
}

/// `AimdLayer` from its applied parameters.
pub(crate) fn aimd_layer(params: &[Param]) -> Result<AimdLayer> {
    let mut b = AimdLayer::builder();
    for p in params {
        b = match (p.method, p.value) {
            ("max_rate", Arg::F64(v)) => b.max_rate(v),
            ("min_rate", Arg::F64(v)) => b.min_rate(v),
            ("additive_increment", Arg::F64(v)) => b.additive_increment(v),
            ("burst", Arg::Count(n)) => b.burst(n as u32),
            other => unreachable!("aimd parameter {other:?}"),
        };
    }
    b.build().context("cannot build the AIMD layer")
}

/// `TailCutLayer` from its applied parameters.
pub(crate) fn tail_cut_layer(params: &[Param]) -> TailCutLayer {
    let mut b = TailCutLayer::builder();
    for p in params {
        b = match (p.method, p.value) {
            ("percentile", Arg::Count(n)) => b.percentile(n as u8),
            ("safety_factor", Arg::F64(f)) => b.safety_factor(f),
            ("min_samples", Arg::Count(n)) => b.min_samples(n),
            ("min_deadline", Arg::Time(d)) => b.min_deadline(d),
            ("max_deadline", Arg::Time(d)) => b.max_deadline(d),
            ("window", Arg::Time(d)) => b.window(d),
            other => unreachable!("tail_cut parameter {other:?}"),
        };
    }
    b.build()
}

/// `RetryLayer` from its applied parameters.
fn retry_layer(params: &[Param]) -> RetryLayer {
    let mut l = RetryLayer::default();
    for p in params {
        l = match (p.method, p.value) {
            ("with_jitter", Arg::Switch(true)) => l.with_jitter(),
            ("with_jitter", Arg::Switch(false)) => l,
            ("with_max_times", Arg::Count(n)) => l.with_max_times(n),
            ("with_min_delay", Arg::Time(d)) => l.with_min_delay(d),
            ("with_max_delay", Arg::Time(d)) => l.with_max_delay(d),
            ("with_factor", Arg::F32(f)) => l.with_factor(f),
            other => unreachable!("retry parameter {other:?}"),
        };
    }
    l
}

/// `TimeoutLayer` from its applied parameters.
fn timeout_layer(params: &[Param]) -> TimeoutLayer {
    let mut l = TimeoutLayer::new();
    for p in params {
        l = match (p.method, p.value) {
            ("with_timeout", Arg::Time(d)) => l.with_timeout(d),
            ("with_io_timeout", Arg::Time(d)) => l.with_io_timeout(d),
            other => unreachable!("timeout parameter {other:?}"),
        };
    }
    l
}

/// Wrap `op` (the service, already traced) in the spec's layers. Retries are reported to the
/// operation's [`OpScope`] (backoff, throttling) when `observe` is set.
#[cfg(test)]
pub(crate) async fn apply_layers(
    op: Operator,
    spec: &OperatorSpec,
    observe: bool,
) -> Result<Operator> {
    apply_layers_with_tail_cut(op, spec, observe, None).await
}

/// [`apply_layers`], reusing an already-warmed [`TailCutLayer`] when given.
#[cfg(test)]
pub(crate) async fn apply_layers_with_tail_cut(
    op: Operator,
    spec: &OperatorSpec,
    observe: bool,
    shared_tail_cut: Option<TailCutLayer>,
) -> Result<Operator> {
    apply_layers_with_recorder(op, spec, observe, shared_tail_cut, None).await
}

/// [`apply_layers_with_tail_cut`], also observing in-memory cache lookups into `recorder`
/// when `layers.cache` is enabled.
pub(crate) async fn apply_layers_with_recorder(
    mut op: Operator,
    spec: &OperatorSpec,
    observe: bool,
    mut shared_tail_cut: Option<TailCutLayer>,
    recorder: Option<std::sync::Arc<crate::trace::Recorder>>,
) -> Result<Operator> {
    for name in LAYER_ORDER {
        let Some(p) = layer_params(spec, name) else {
            continue;
        };
        op = match name {
            "timeout" => op.layer(timeout_layer(&p)),
            "tail_cut" => op.layer(shared_tail_cut.take().unwrap_or_else(|| tail_cut_layer(&p))),
            "concurrent_limit" => {
                let mut layer = ConcurrentLimitLayer::new(count(&p, "permits").unwrap_or(1));
                let http = count(&p, "with_http_concurrent_limit");
                if let Some(h) = http {
                    layer = layer.with_http_concurrent_limit(h);
                }
                let op = op.layer(layer);
                // The stamp wraps the transport the HTTP semaphore just wrapped: a request is
                // stamped before it waits for its HTTP permit, wherever the layer sits in
                // the stack.
                if observe && http.is_some() {
                    op.layer(oprobe_trace::QueueStampLayer)
                } else {
                    op
                }
            }
            "aimd" => {
                let op = op.layer(aimd_layer(&p)?);
                // Stamped before it waits for a token: the wait is queue time.
                if observe {
                    op.layer(oprobe_trace::QueueStampLayer)
                } else {
                    op
                }
            }
            "throttle" => op.layer(ThrottleLayer::new(
                bytes(&p, "bandwidth") as u32,
                bytes(&p, "burst") as u32,
            )),
            "retry" => {
                let layer = retry_layer(&p);
                if observe {
                    op.layer(layer.with_notify(|ev: opendal::layers::RetryEvent<'_>| {
                        if let Some(s) = OpScope::current() {
                            let msg = ev.err.message();
                            let cut =
                                matches!(msg, "cancelled by tail cut" | "io cancelled by tail cut")
                                    || msg.contains("tail cut");
                            // 429/503 responses mark the scope throttled when they are
                            // recorded (`OpScope::push_request`); OpenDAL's kind covers the
                            // rest.
                            s.record_retry_with_cut(
                                ev.retry_after,
                                ev.err.kind() == opendal::ErrorKind::RateLimited,
                                cut,
                            );
                        }
                    }))
                } else {
                    op.layer(layer)
                }
            }
            "cache" => {
                let memory = bytes(&p, "memory") as usize;
                // The cache fetches a miss on its own task: beneath it, the fetch rejoins the
                // read that missed (9.10 T1).
                let op = match &recorder {
                    Some(rec) if observe => op.layer(crate::trace::CacheFetchLayer::new(rec)),
                    _ => op,
                };
                let op = op.layer(cache_layer(memory).await?);
                match &recorder {
                    Some(rec) if observe => {
                        op.layer(crate::trace::CacheObserveLayer::new(rec.clone()))
                    }
                    _ => op,
                }
            }
            other => unreachable!("layer {other}"),
        };
    }
    Ok(op)
}

/// Shards of the in-memory cache: one, so `layers.cache.memory` is one byte budget.
///
/// Each entry weighs its chunk's size. Foyer splits its capacity evenly between its shards (8
/// by default) and picks an entry's shard by hash: a budget that covers the chunks read still
/// evicts whenever the hash fills one shard before the others. With one shard, the budget
/// holds any set of chunks that fits it.
pub(crate) const CACHE_SHARDS: usize = 1;

/// `CacheLayer`'s chunk: OpenDAL's default, 1 MiB. A read fetches and caches the aligned chunks
/// it touches.
pub(crate) const CACHE_CHUNK_BYTES: u64 = 1 << 20;

/// The chunk a cache of `memory_bytes` uses: OpenDAL's default, or the whole budget when it is
/// smaller (a chunk larger than the budget could never be kept).
pub(crate) fn cache_chunk_bytes(memory_bytes: usize) -> usize {
    (CACHE_CHUNK_BYTES as usize).min(cache_max_entry_bytes(memory_bytes).max(1))
}

/// The largest entry a cache of `memory_bytes` admits: anything that fits the budget. The one
/// admission rule of `layers.cache`, used by the measured cache and by the generated Rust.
pub(crate) fn cache_max_entry_bytes(memory_bytes: usize) -> usize {
    memory_bytes / CACHE_SHARDS
}

/// The largest budget `prove` proposes for `layers.cache` (an in-memory cache).
pub(crate) const CACHE_MAX_SIZED_BYTES: u64 = 1 << 30;

/// What `CacheLayer` fetches of an object of `size_bytes` whose largest read was `read_bytes`:
/// the read rounded up to whole chunks, plus a chunk for the alignment of a range, never more
/// than the object (the rows carry no offsets, so this is the most a range can cost).
pub(crate) fn cache_fetch_bytes(size_bytes: u64, read_bytes: u64) -> u64 {
    let chunks = read_bytes.div_ceil(CACHE_CHUNK_BYTES) + u64::from(read_bytes < size_bytes);
    size_bytes.min(chunks.max(1) * CACHE_CHUNK_BYTES)
}

impl Cache {
    /// The budget `prove` gives a cache for a run that read `read_set_bytes` of distinct
    /// objects, the largest of `largest_object_bytes`: the read set with a quarter of headroom,
    /// between 16 MiB and [`CACHE_MAX_SIZED_BYTES`], which the admission rule
    /// ([`cache_max_entry_bytes`]) makes enough to keep the largest object, so a sized cache
    /// cannot be one that admits nothing it was sized for. `Err` (with the reason) when the
    /// largest object is above the ceiling: 9.2 proposed `memory = 5GiB` for reads of a 5 GiB
    /// object, to be fetched whole on the first of them.
    pub(crate) fn sized_for(
        read_set_bytes: u64,
        largest_object_bytes: u64,
    ) -> Result<Self, String> {
        if largest_object_bytes.saturating_mul(CACHE_SHARDS as u64) > CACHE_MAX_SIZED_BYTES {
            return Err(format!(
                "the reads touched {} of one object: oprobe sizes no in-memory cache above {}",
                ByteSize(largest_object_bytes),
                ByteSize(CACHE_MAX_SIZED_BYTES)
            ));
        }
        let budget = ((read_set_bytes as f64 * 1.25) as u64).clamp(16 << 20, CACHE_MAX_SIZED_BYTES);
        Ok(Self {
            memory: ByteSize(budget),
        })
    }
}

/// The in-memory foyer cache of `layers.cache.memory`: at most `memory_bytes` of cached data.
/// Each entry weighs its value's length (foyer's default weighs every entry 1, so "1 KiB" held
/// 1024 objects of any size), and an object larger than [`cache_max_entry_bytes`] is not
/// admitted (foyer would keep an entry heavier than its shard). `CacheLayer` stores chunks
/// ([`cache_chunk_bytes`]) and its metadata in it.
pub(crate) async fn memory_cache(
    memory_bytes: usize,
) -> Result<foyer::HybridCache<FoyerKey, FoyerValue>> {
    let max_entry = cache_max_entry_bytes(memory_bytes);
    foyer::HybridCacheBuilder::new()
        .memory(memory_bytes.max(1))
        .with_shards(CACHE_SHARDS)
        .with_weighter(|_: &FoyerKey, v: &FoyerValue| v.len())
        .with_filter(move |_: &FoyerKey, v: &FoyerValue| v.len() <= max_entry)
        .storage()
        .build()
        .await
        .context("cannot build the in-memory foyer cache")
}

/// `layers.cache`: OpenDAL 0.60's `CacheLayer` over an in-memory foyer cache of
/// `memory_bytes` ([`memory_cache`]). It caches the aligned chunks a read touches, not whole
/// objects, so a range read caches its range.
pub(crate) async fn cache_layer(memory_bytes: usize) -> Result<CacheLayer> {
    let store = Operator::new(Foyer::new().cache(memory_cache(memory_bytes).await?))
        .context("cannot build the foyer cache operator")?;
    Ok(CacheLayer::new(store)
        .context("cannot build the cache layer")?
        .with_chunk_size(cache_chunk_bytes(memory_bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `CacheLayer` fetches a miss on a task of its own: the miss counts as a miss, inside the
    /// read that missed, and opens no operation of its own (9.9 counted every miss a hit, with
    /// the fetch's requests outside the read and, beneath the cache, two more operations).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cache_miss_fetched_on_the_caches_task_is_a_miss() {
        let (trace, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
        let op = opendal::Operator::new(opendal::services::Memory::default())
            .unwrap()
            .layer(trace)
            .layer(cache_layer(1500).await.unwrap())
            .layer(handle.cache_layer());
        op.write("a", vec![1u8; 1024]).await.unwrap();
        op.write("b", vec![2u8; 1024]).await.unwrap();
        // The cache holds one object: reading a and b in turn misses every time.
        for _ in 0..10 {
            assert_eq!(op.read("a").await.unwrap().len(), 1024);
            assert_eq!(op.read("b").await.unwrap().len(), 1024);
        }
        let snap = handle.snapshot();
        assert_eq!(snap.cache.lookups, 20, "{:?}", snap.cache);
        assert_eq!(snap.cache.hits, 0, "{:?}", snap.cache);
        assert_eq!(snap.summary.ops, 22, "{:?}", snap.summary);
    }

    /// A read that joins a fetch in flight (`CacheLayer`'s coalesced waiter) is a miss too: 9.10
    /// marked only the lookups registered when the fetch began, so a later one counted as a
    /// hit, its wait as cache time (9.11 A1).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_herd_waiter_on_a_fetch_in_flight_is_a_miss() {
        use crate::lab::{LabConfig, LabServer};
        let faults = LabConfig {
            base_ttfb_delay: std::time::Duration::from_millis(300),
            ..Default::default()
        };
        let lab = LabServer::spawn("127.0.0.1:0", faults).await.unwrap();
        let target = lab.profile("b").operator.target().unwrap();
        let base = crate::engine::operator::base_operator(&target).unwrap();
        let (trace, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
        let base = base.layer(trace);
        base.write("a", vec![1u8; 4096]).await.unwrap();
        let op = base
            .layer(cache_layer(1 << 20).await.unwrap())
            .layer(handle.cache_layer());
        let first = {
            let op = op.clone();
            tokio::spawn(async move { op.read("a").await.unwrap().len() })
        };
        // `CacheLayer` fetches the first chunk with one ranged GET (300 ms to its first byte):
        // at 150 ms the second read joins that fetch.
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(op.read("a").await.unwrap().len(), 4096);
        assert_eq!(first.await.unwrap(), 4096);
        let snap = handle.snapshot();
        assert_eq!(snap.cache.lookups, 2, "{:?}", snap.cache);
        assert_eq!(snap.cache.hits, 0, "{:?}", snap.cache);
    }

    /// One `TraceLayer` on two operators: a call on one never joins the other's pending cache
    /// lookup of the same path (9.10 keyed lookups by the path alone, and the call's whole
    /// operation was charged to the other operator, 9.11 A1).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_shared_trace_layer_keeps_each_operators_operations() {
        use crate::lab::{LabConfig, LabServer};
        let faults = LabConfig {
            base_ttfb_delay: std::time::Duration::from_millis(300),
            ..Default::default()
        };
        let lab = LabServer::spawn("127.0.0.1:0", faults).await.unwrap();
        let target = lab.profile("b").operator.target().unwrap();
        let (trace, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
        let cached_base = crate::engine::operator::base_operator(&target)
            .unwrap()
            .layer(trace.clone());
        cached_base.write("k", vec![1u8; 4096]).await.unwrap();
        let other = opendal::Operator::new(opendal::services::Memory::default())
            .unwrap()
            .layer(trace);
        other.write("k", vec![2u8; 16]).await.unwrap();
        let cached = cached_base
            .layer(cache_layer(1 << 20).await.unwrap())
            .layer(handle.cache_layer());
        let miss = {
            let op = cached.clone();
            tokio::spawn(async move { op.read("k").await.unwrap().len() })
        };
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        // While the cached operator's miss waits, the other operator reads the same path.
        assert_eq!(other.read("k").await.unwrap().len(), 16);
        assert_eq!(miss.await.unwrap(), 4096);
        let snap = handle.snapshot();
        // Two writes, the miss and the other read: each an operation of its own.
        assert_eq!(snap.summary.ops, 4, "{:?}", snap.summary);
        assert_eq!(snap.cache.lookups, 1, "{:?}", snap.cache);
    }

    /// `cache = { memory = "1KiB" }` holds 1 KiB of data, not 1024 objects: a 1 KiB cache
    /// cannot keep 64 MiB (9.0 weighed every entry 1, so it "fit" 1024 × 64 KiB).
    #[tokio::test]
    async fn the_cache_budget_is_bytes_not_entries() {
        let cache = memory_cache(1024).await.unwrap();
        for i in 0..1024 {
            cache.insert(
                FoyerKey {
                    path: format!("k{i}"),
                },
                FoyerValue(opendal::Buffer::from(vec![0u8; 64 * 1024])),
            );
        }
        assert!(
            cache.memory().usage() <= 1024,
            "{} bytes cached",
            cache.memory().usage()
        );
        // A small value fits and is served.
        let key = FoyerKey {
            path: "small".into(),
        };
        cache.insert(
            key.clone(),
            FoyerValue(opendal::Buffer::from(vec![1u8; 100])),
        );
        assert!(cache.memory().contains(&key));
    }

    #[tokio::test]
    async fn every_layer_builds_and_serves() {
        let spec = OperatorSpec::parse(
            "url = \"memory://\"\n[layers]\nconcurrent_limit = { http = 4, operations = 8 }\ntail_cut = true\nthrottle = { bandwidth = \"64MiB\", burst = \"8MiB\" }\ncache = { memory = \"8MiB\" }\n",
        )
        .unwrap();
        let base = Operator::new(opendal::services::Memory::default()).unwrap();
        let op = apply_layers(base, &spec, true).await.unwrap();
        op.write("a", vec![1u8; 1024]).await.unwrap();
        assert_eq!(op.read("a").await.unwrap().len(), 1024);
        // Read twice: the second read can come from the cache.
        assert_eq!(op.read("a").await.unwrap().len(), 1024);
        let t = spec.target().unwrap();
        assert_eq!(t.scheme, "memory");
    }

    /// An in-memory service and the same service under `layers` (a `[layers]` table).
    async fn stack(layers: &str) -> (Operator, Operator) {
        let spec =
            OperatorSpec::parse(&format!("url = \"memory://\"\n[layers]\n{layers}\n")).unwrap();
        let service = Operator::new(opendal::services::Memory::default()).unwrap();
        let op = apply_layers(service.clone(), &spec, false).await.unwrap();
        (service, op)
    }

    /// Any object that fits `layers.cache.memory` is cached and served from the cache. 9.1
    /// split the budget in 8 shards and admitted only objects up to an eighth of it: a cache
    /// "sized" to hold the objects could hold none of them. 10.0 caches 1 MiB chunks
    /// (`CacheLayer`), and only objects with an identity (S3's etag; the memory service has
    /// none, and its reads pass through).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_object_within_the_cache_budget_is_admitted_and_served() {
        use crate::lab::{LabConfig, LabServer};
        const BUDGET: usize = 2 << 20;
        let lab = LabServer::spawn("127.0.0.1:0", LabConfig::default())
            .await
            .unwrap();
        let target = lab.profile("b").operator.target().unwrap();
        // The trace layer carries the HTTP transport (oprobe's instrumented one).
        let service = crate::engine::operator::base_operator(&target)
            .unwrap()
            .layer(oprobe_trace::layer(oprobe_trace::Config::default()).0);
        let spec =
            OperatorSpec::parse("url = \"memory://\"\n[layers]\ncache = { memory = \"2MiB\" }\n")
                .unwrap();
        let op = apply_layers(service.clone(), &spec, false).await.unwrap();
        assert_eq!(cache_max_entry_bytes(BUDGET), BUDGET);
        // More than an eighth of the budget, then half of it beside the first (the budget also
        // holds `CacheLayer`'s metadata entries: `prove` sizes a quarter of headroom).
        for (key, len) in [("quarter", BUDGET / 4), ("half", BUDGET / 2)] {
            let data = vec![len as u8; len];
            service.write(key, data.clone()).await.unwrap();
            assert_eq!(op.read(key).await.unwrap().to_vec(), data);
            // Gone from the service: only the cache can serve it now.
            service.delete(key).await.unwrap();
            assert_eq!(op.read(key).await.unwrap().to_vec(), data, "{key}");
            assert_eq!(op.read_with(key).range(5..9).await.unwrap().len(), 4);
        }
        // Over the budget: read through, whole.
        service.write("over", vec![0u8; BUDGET + 1]).await.unwrap();
        assert_eq!(op.read("over").await.unwrap().len(), BUDGET + 1);
    }

    /// The budget `prove` sizes admits the largest object the run read. 9.1 sized from the
    /// dataset's nominal object size and capped the budget at 1 GiB after that, while the
    /// cache admitted an eighth of its budget: an object above 128 MiB, or larger than the
    /// nominal size, got a "sized" cache that never kept it.
    #[test]
    fn the_sized_cache_admits_the_largest_object_read() {
        const MIB: u64 = 1 << 20;
        // (distinct bytes read, largest object, the budget).
        for (read_set, largest, budget) in [
            // Small objects: the floor.
            (100 * 4096, 4096, 16 * MIB),
            // The read set with a quarter of headroom.
            (64 * MIB, MIB, 80 * MIB),
            // Three 300 MiB objects (9.1: 1 GiB in 8 shards of 128 MiB, none admitted).
            (900 * MIB, 300 * MIB, 1024 * MIB),
            // A read set above the cap: the cap, which still admits each object.
            (4096 * MIB, 512 * MIB, 1024 * MIB),
        ] {
            let sized = Cache::sized_for(read_set, largest).unwrap().memory.0;
            assert_eq!(sized, budget, "{read_set} bytes read, largest {largest}");
            assert!(
                cache_max_entry_bytes(sized as usize) as u64 >= largest,
                "a cache of {sized} bytes does not admit its largest object ({largest})"
            );
        }
    }

    /// K3-7: 9.2 sized `memory = 5GiB` for reads of a 5 GiB object (asserted here until 9.3:
    /// "one object above the cap: the budget is that object"), and a cache for ranged reads
    /// that fetched every object whole (`FoyerLayer`; 10.0's `CacheLayer` fetches chunks).
    #[test]
    fn a_cache_that_would_fetch_huge_objects_whole_is_not_sized() {
        const MIB: u64 = 1 << 20;
        let why = Cache::sized_for(5120 * MIB, 5120 * MIB).unwrap_err();
        assert!(why.contains("5GiB") && why.contains("1GiB"), "{why}");
        // Exactly the ceiling still fits.
        assert_eq!(
            Cache::sized_for(1024 * MIB, 1024 * MIB).unwrap().memory.0,
            1024 * MIB
        );
        // A 4 KiB range of a 5 GiB object: `CacheLayer` fetches its chunks (at most two),
        // not the object (`FoyerLayer` fetched 5 GiB), and the cache is sized.
        let fetched = cache_fetch_bytes(5120 * MIB, 4096);
        assert_eq!(fetched, 2 * MIB);
        assert_eq!(
            Cache::sized_for(100 * fetched, fetched).unwrap().memory.0,
            250 * MIB
        );
        // Whole 64 MiB objects: the chunks are the object.
        assert_eq!(cache_fetch_bytes(64 * MIB, 64 * MIB), 64 * MIB);
    }

    /// OpenDAL 0.60's `TailCutLayer` acts from its first samples: 0.59 ignored every latency
    /// of its first 10 s (its first slice had no start time), and 9.10–9.12 warmed every run
    /// and trial with the layer up for 11.5 s past that blind start.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn tail_cut_cuts_within_its_first_seconds() {
        use crate::lab::{LabConfig, LabServer};
        let faults = LabConfig {
            straggler_every_n: 20,
            straggler_delay: Duration::from_secs(2),
            ..Default::default()
        };
        let lab = LabServer::spawn("127.0.0.1:0", faults).await.unwrap();
        let target = lab.profile("b").operator.target().unwrap();
        // The trace layer carries the HTTP transport.
        let service = crate::engine::operator::base_operator(&target)
            .unwrap()
            .layer(oprobe_trace::layer(oprobe_trace::Config::default()).0);
        service.write("k", vec![1u8; 1024]).await.unwrap();
        let spec = OperatorSpec::parse(
            "url = \"memory://\"\n[layers]\ntail_cut = true\nretry = { min_delay = \"1ms\" }\n",
        )
        .unwrap();
        let op = apply_layers(service, &spec, false).await.unwrap();
        let t0 = std::time::Instant::now();
        for _ in 0..200 {
            assert_eq!(op.read("k").await.unwrap().len(), 1024);
        }
        let elapsed = t0.elapsed();
        // Ten stragglers of 2 s: uncut, they alone take 20 s; the layer (32 samples, a 50 ms
        // floor) cuts the ones after its first 32 reads.
        assert!(elapsed < Duration::from_secs(8), "{elapsed:?}");
    }

    /// `ThrottleLayer` is outside `ConcurrentLimitLayer` and the timers: a write that waits
    /// for its bytes holds no operation permit and is not a call the io timeout severs. In
    /// 9.1 the throttle was innermost: the wait held the permit and ended as "io timeout".
    #[tokio::test(start_paused = true)]
    async fn a_throttled_write_waits_without_a_permit_and_outside_the_timeout() {
        // One byte per second after a burst of 4 KiB; one operation at a time.
        let (_, op) = stack(
            "retry = false\nconcurrent_limit = { operations = 1 }\nthrottle = { bandwidth = 1, burst = 4096 }",
        )
        .await;
        op.write("first", vec![0u8; 4096]).await.unwrap();
        // The burst is spent: this write waits for the throttle (over an hour of real time).
        let mut second = std::pin::pin!(op.write("second", vec![0u8; 4096]));
        assert!(futures::poll!(second.as_mut()).is_pending());
        // The one operation permit is free: another operation goes through at once.
        tokio::time::timeout(Duration::from_secs(1), op.stat("first"))
            .await
            .expect("the throttled write holds the operation permit while it waits")
            .unwrap();
        // Six io timeouts later the write still waits: no timer runs over the throttle.
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(futures::poll!(second.as_mut()).is_pending());
    }

    /// `ConcurrentLimitLayer` is outside `TimeoutLayer` (and `TailCutLayer`, which sits
    /// between them): a call that queues for an operation permit is not timed while it
    /// queues. In 9.1 the limiter was inside both: the queued call ended as a timeout.
    #[tokio::test(start_paused = true)]
    async fn waiting_for_an_operation_permit_is_not_timed() {
        let (_, op) = stack(
            "retry = false\ntail_cut = true\nconcurrent_limit = { operations = 1 }\ntimeout = { op = \"1s\", io = \"1s\" }",
        )
        .await;
        op.write("a", vec![7u8; 16]).await.unwrap();
        // A writer keeps the one permit from its first write until it is dropped.
        let mut holder = op.writer("held").await.unwrap();
        holder.write(vec![0u8; 16]).await.unwrap();
        // `stat` is under the operation timeout, a read under the io timeout: both queue for
        // five times their timeout and are still waiting.
        let mut stat = std::pin::pin!(op.stat("a"));
        let mut read = std::pin::pin!(op.read("a"));
        let queued = Duration::from_secs(5);
        assert!(tokio::time::timeout(queued, stat.as_mut()).await.is_err());
        assert!(tokio::time::timeout(queued, read.as_mut()).await.is_err());
        // The permit comes back: both complete.
        drop(holder);
        assert_eq!(stat.await.unwrap().content_length(), 16);
        assert_eq!(read.await.unwrap().to_vec(), vec![7u8; 16]);
    }
}
