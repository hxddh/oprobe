//! Per-logical-operation trace scope, propagated through OpenDAL's async stack via a
//! task-local and through OpenDAL's background executor via [`ScopePropagatingExecutor`].

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use opendal_core::raw::BoxedStaticFuture;
use opendal_core::{Execute, Executor};

use crate::Recorder;
use crate::record::RequestRecord;

tokio::task_local! {
    static CURRENT: Arc<OpScope>;
    static CACHE_PROBE: Arc<AtomicU64>;
    static SPAWNED_AT: Instant;
}

/// When OpenDAL started the current task, if it is one of its own (a chunk of a concurrent
/// read): the call it works for was made by then, however late the task runs.
pub(crate) fn spawned_at() -> Option<Instant> {
    SPAWNED_AT.try_with(|t| *t).ok()
}

/// Run `fut` with an isolated per-lookup backend request counter (`0` if answered from cache).
pub async fn with_cache_probe<F: Future>(probe: Arc<AtomicU64>, fut: F) -> F::Output {
    CACHE_PROBE.scope(probe, fut).await
}

/// Synchronous counterpart of [`with_cache_probe`] (for `Drop` paths that tear down streams).
pub fn with_cache_probe_sync<R>(probe: Arc<AtomicU64>, f: impl FnOnce() -> R) -> R {
    CACHE_PROBE.sync_scope(probe, f)
}

/// Note that one backend request ran in the current task (increments any active cache probe).
pub fn note_backend_request() {
    let _ = CACHE_PROBE.try_with(|p| {
        p.fetch_add(1, Ordering::AcqRel);
    });
}

/// Cache lookups waiting on a fetch, by path (9.10 T1).
///
/// A cache layer may fetch a miss on a task of its own (`tokio::spawn`, as `FoyerLayer` did): the
/// lookup's task-locals (its [`OpScope`] and cache probe) do not reach that task, so the miss
/// read as a hit and its backend requests belonged to no operation. A lookup registers here
/// while it waits; a call beneath the cache that arrives without a scope, on a path a lookup
/// waits for, is that lookup's fetch ([`CacheFetches::adopt`]).
#[derive(Default)]
pub struct CacheFetches {
    pending: std::sync::atomic::AtomicUsize,
    next: AtomicU64,
    map: Mutex<std::collections::HashMap<String, Key>>,
}

/// One key's lookups and the fetches running for it.
#[derive(Default)]
struct Key {
    waiting: Vec<Waiting>,
    /// Fetches adopted and still reading: a lookup that registers meanwhile joins one (foyer's
    /// herd waiter) and is a miss (9.11 A1: it counted as a hit).
    fetching: usize,
}

impl std::fmt::Debug for CacheFetches {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CacheFetches")
    }
}

/// A lookup waiting on a fetch: its registration token, its operation and its probe.
type Waiting = (u64, Arc<OpScope>, Arc<AtomicU64>);

/// The key of a lookup: the service (its name and root) and the path. One `TraceLayer` may
/// serve several operators (9.11 A1: a path alone let one operator's call join another's).
pub fn cache_key(info: &opendal_core::raw::ServiceInfo, path: &str) -> String {
    format!("{}\u{0}{}\u{0}{path}", info.name(), info.root())
}

/// A lookup's registration in [`CacheFetches`]: removed when dropped.
pub struct CacheFetchGuard {
    fetches: Arc<CacheFetches>,
    key: String,
    token: u64,
}

impl Drop for CacheFetchGuard {
    fn drop(&mut self) {
        let mut map = self.fetches.map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = map.get_mut(&self.key) {
            k.waiting.retain(|(t, _, _)| *t != self.token);
            if k.waiting.is_empty() && k.fetching == 0 {
                map.remove(&self.key);
            }
        }
        self.fetches.pending.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A fetch adopted by a lookup, while it reads ([`CacheFetches::adopt`]): when it ends, every
/// lookup still waiting on the key waited on it.
pub struct FetchInFlight {
    fetches: Arc<CacheFetches>,
    key: String,
}

impl Drop for FetchInFlight {
    fn drop(&mut self) {
        let mut map = self.fetches.map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = map.get_mut(&self.key) {
            k.fetching = k.fetching.saturating_sub(1);
            for (_, _, probe) in &k.waiting {
                probe.fetch_add(1, Ordering::AcqRel);
            }
            if k.waiting.is_empty() && k.fetching == 0 {
                map.remove(&self.key);
            }
        }
    }
}

impl CacheFetches {
    /// No lookup waits: a call beneath the cache has nothing to adopt (the fast path).
    pub fn idle(&self) -> bool {
        self.pending.load(Ordering::Acquire) == 0
    }

    /// Register a lookup of `key` ([`cache_key`]) by `scope`, with its probe, until the guard
    /// drops. A lookup that registers while a fetch of the key reads waits on that fetch: a miss.
    pub fn register(
        self: &Arc<Self>,
        key: String,
        scope: Arc<OpScope>,
        probe: Arc<AtomicU64>,
    ) -> CacheFetchGuard {
        let token = self.next.fetch_add(1, Ordering::Relaxed);
        self.pending.fetch_add(1, Ordering::AcqRel);
        {
            let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
            let k = map.entry(key.clone()).or_default();
            if k.fetching > 0 {
                probe.fetch_add(1, Ordering::AcqRel);
            }
            k.waiting.push((token, scope, probe));
        }
        CacheFetchGuard {
            fetches: self.clone(),
            key,
            token,
        }
    }

    /// The lookup a call on `key` without a scope fetches for: the first that waits on it, with
    /// the fetch held in flight until the returned guard drops. Every lookup waiting on `key` is
    /// a miss (the others wait on the same fetch), so each probe is marked.
    pub fn adopt(
        self: &Arc<Self>,
        key: &str,
    ) -> Option<(Arc<OpScope>, Arc<AtomicU64>, Arc<FetchInFlight>)> {
        if self.pending.load(Ordering::Acquire) == 0 {
            return None;
        }
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        let k = map.get_mut(key)?;
        let (scope, probe) = k.waiting.first().map(|(_, s, p)| (s.clone(), p.clone()))?;
        for (_, _, p) in &k.waiting {
            p.fetch_add(1, Ordering::AcqRel);
        }
        k.fetching += 1;
        Some((
            scope,
            probe,
            Arc::new(FetchInFlight {
                fetches: self.clone(),
                key: key.to_owned(),
            }),
        ))
    }
}

impl CacheFetches {
    /// A fetch of `key` beneath the cache that runs in an operation's own scope (OpenDAL 0.60's
    /// `CacheLayer` fills a chunk on a task carrying the lookup's scope): held in flight until
    /// the guard drops, so a lookup that joins it meanwhile (the cache's coalesced waiter) is a
    /// miss, as with [`CacheFetches::adopt`]. `None` when no lookup waits on `key`.
    pub fn in_scope(self: &Arc<Self>, key: &str) -> Option<Arc<FetchInFlight>> {
        if self.pending.load(Ordering::Acquire) == 0 {
            return None;
        }
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        let k = map.get_mut(key)?;
        for (_, _, p) in &k.waiting {
            p.fetch_add(1, Ordering::AcqRel);
        }
        k.fetching += 1;
        Some(Arc::new(FetchInFlight {
            fetches: self.clone(),
            key: key.to_owned(),
        }))
    }
}

/// Run `fut` in `scope`, with `probe` as its cache probe (an adopted fetch, [`CacheFetches`]).
pub async fn in_fetch<F: Future>(scope: Arc<OpScope>, probe: Arc<AtomicU64>, fut: F) -> F::Output {
    CURRENT.scope(scope, CACHE_PROBE.scope(probe, fut)).await
}

static NEXT_OP_ID: AtomicU64 = AtomicU64::new(1);

/// Maximum backend requests retained per logical operation (counts are always exact).
pub const MAX_REQUESTS_PER_OP: usize = 512;

/// Maximum network spans kept for the requests past [`MAX_REQUESTS_PER_OP`] (the nearest are
/// merged beyond).
pub const MAX_OVERFLOW_SPANS: usize = 256;

/// Maximum retry backoff intervals retained per logical operation.
pub const MAX_RETRY_WAITS_PER_OP: usize = 256;

#[derive(Default, Debug)]
pub struct OpScopeData {
    pub requests: Vec<RequestRecord>,
    pub dropped_requests: u64,
    /// Of `dropped_requests`, those the service throttled.
    pub dropped_throttled: u64,
    /// The time on the network of `dropped_requests` (offsets from the operation's start,
    /// merged, at most [`MAX_OVERFLOW_SPANS`]): the operation's time breakdown counts it as
    /// the backend's (9.10 T2: it was left as the client's).
    pub overflow_net: Vec<(u64, u64)>,
    pub cache_lookups: u64,
    pub cache_hits: u64,
    pub cache_hit_bytes: u64,
    pub cache_lookup_us: u64,
    pub retries: u64,
    /// The status of a credential request that was refused (401, 403) and that no storage
    /// request followed: what the operation failed with.
    pub signer_refused: Option<u16>,
    pub retry_backoff_us: u64,
    /// Backoff sleeps between retry attempts, as `[start, end)` offsets (µs) from the
    /// operation's start (at most [`MAX_RETRY_WAITS_PER_OP`]; `retry_backoff_us` is exact).
    pub retry_waits: Vec<(u64, u64)>,
    pub throttled: bool,
    /// Set by [`OpScope::take`]: the operation is complete and its data handed over.
    pub closed: bool,
    /// Requests already handed to the exporter as they were captured (the first ones of
    /// `requests`): its completion exports only the others.
    pub exported_requests: usize,
    /// The ranges a read asked for, when the workload is recorded
    /// ([`crate::Config::record_workload`]).
    pub ranges: Vec<crate::workload::RangeAsked>,
    /// It asked for more than [`crate::workload::MAX_RANGES_PER_OP`].
    pub ranges_truncated: bool,
    /// The unit of the application's work it belongs to ([`crate::label`]).
    pub unit: Option<Arc<crate::unit::Unit>>,
}

/// The most paths one operation remembers to hide (a batch delete names many).
const MAX_KEYS: usize = 64;

/// Collects everything that happened underneath one logical operation.
#[derive(Debug)]
pub struct OpScope {
    pub id: u64,
    pub started: Instant,
    /// Whether this op started inside the measurement window.
    pub measured: bool,
    data: Mutex<OpScopeData>,
    /// Await-tree registry for capturing call stacks of sub-tasks spawned by OpenDAL.
    tree: Mutex<Option<await_tree::Registry>>,
    subtasks: AtomicU64,
    /// Where requests that finish after the operation completed go (OpenDAL background tasks
    /// still running, response bodies dropped late), so they are counted, not lost.
    late: Option<Arc<Recorder>>,
    /// The paths the operation names, never recorded: an error text that names one gets its
    /// hashed form instead ([`RequestRecord::hide_keys`]). At most [`MAX_KEYS`]; past that, a
    /// path in OpenDAL's error context is still hashed.
    keys: Mutex<Vec<String>>,
}

/// Await-tree key of a sub-task spawned on behalf of operation `.0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SubTaskKey(pub u64, pub u64);

impl OpScope {
    pub fn new(measured: bool) -> Arc<Self> {
        Self::new_at(measured, Instant::now(), None)
    }

    /// A scope whose operation started at `started` (request offsets count from it). Requests
    /// recorded after the operation completed go to `late`.
    pub fn new_at(measured: bool, started: Instant, late: Option<Arc<Recorder>>) -> Arc<Self> {
        Arc::new(Self {
            id: NEXT_OP_ID.fetch_add(1, Ordering::Relaxed),
            started,
            measured,
            data: Mutex::new(OpScopeData {
                unit: crate::unit::Unit::current(),
                ..Default::default()
            }),
            tree: Mutex::new(None),
            subtasks: AtomicU64::new(0),
            late,
            keys: Mutex::new(Vec::new()),
        })
    }

    /// A path the operation names, for [`OpScope::clean`]: its own, `rename`'s and `copy`'s
    /// source, each path of a batch delete.
    pub(crate) fn add_key(&self, path: &str) {
        let mut keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        if keys.len() < MAX_KEYS && !keys.iter().any(|k| k == path) {
            keys.push(path.to_owned());
        }
    }

    /// `rec` as it may be recorded or exported: without the credentials of any URL in its
    /// error text, and without this operation's keys in it (9.7: OpenDAL's `path` and `url`
    /// contexts put the whole key in the file, which "never holds a key").
    pub(crate) fn clean(&self, rec: &mut RequestRecord) {
        rec.redact();
        if rec.error.is_some() {
            rec.hide_keys(&self.keys.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }

    /// Run `fut` with this scope installed as the current task-local scope.
    pub async fn run<F: Future>(self: &Arc<Self>, fut: F) -> F::Output {
        CURRENT.scope(self.clone(), fut).await
    }

    /// Run `f` synchronously with this scope installed as the current task-local scope.
    pub fn sync_run<R>(self: &Arc<Self>, f: impl FnOnce() -> R) -> R {
        CURRENT.sync_scope(self.clone(), f)
    }

    pub fn set_tree_registry(&self, reg: await_tree::Registry) {
        *self.tree.lock().unwrap_or_else(|e| e.into_inner()) = Some(reg);
    }

    pub fn current() -> Option<Arc<OpScope>> {
        CURRENT.try_with(|s| s.clone()).ok()
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut OpScopeData) -> R) -> R {
        let mut g = self.data.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut g)
    }

    pub fn push_request(&self, mut rec: RequestRecord) {
        note_backend_request();
        self.clean(&mut rec);
        if let Some(r) = &self.late
            && rec.is_signer()
        {
            // The service's signer refreshing its credentials: not the operation's storage
            // traffic, but time it waited on the network.
            self.with(|d| {
                d.signer_refused = Some(rec.status).filter(|s| matches!(s, 401 | 403));
                if !d.closed {
                    d.note_overflow_span(&rec);
                }
            });
            r.record_unscoped(&rec, false);
            return;
        }
        // The exporter sees each request as it is captured, not when its operation completes (a
        // failed call may wait for a retry that never comes). Without the lock: the hook may
        // call `Handle::snapshot`, which takes the locks of reads in progress first.
        let exported = self.late.as_ref().is_some_and(|r| r.export_request(&rec));
        let late = self.with(|d| {
            if d.closed {
                return Some((rec, true));
            }
            d.exported_requests += usize::from(exported);
            d.signer_refused = None;
            if rec.is_throttle() {
                d.throttled = true;
            }
            if d.requests.len() < MAX_REQUESTS_PER_OP {
                // Most operations issue one request: no room for four records up front.
                if d.requests.capacity() == 0 {
                    d.requests.reserve_exact(1);
                }
                d.requests.push(rec);
            } else {
                // No row: its bytes, API and status still count, and its time on the network
                // (9.10 T2).
                d.dropped_requests += 1;
                if rec.is_throttle() {
                    d.dropped_throttled += 1;
                }
                d.note_overflow_span(&rec);
                return Some((rec, false));
            }
            None
        });
        match (late, &self.late, self.measured) {
            (Some((rec, true)), Some(r), true) => r.record_unscoped(&rec, exported),
            (Some((rec, false)), Some(r), measured) => r.record_overflow_request(&rec, measured),
            _ => {}
        }
    }

    /// Number of backend requests recorded on this scope so far.
    pub fn requests_recorded(&self) -> u64 {
        self.with(|d| d.requests.len() as u64 + d.dropped_requests)
    }

    /// Record a local cache lookup (hit or miss) performed for this operation.
    pub fn record_cache_lookup(&self, hit: bool, hit_bytes: u64, lookup_us: u64) {
        self.with(|d| {
            if d.closed {
                return;
            }
            d.cache_lookups += 1;
            d.cache_lookup_us += lookup_us;
            if hit {
                d.cache_hits += 1;
                d.cache_hit_bytes += hit_bytes;
            }
        });
    }

    /// The retry layer is about to sleep `backoff` before the next attempt: account the
    /// attempt and the wait interval (attributed to *retry* in the time breakdown).
    pub fn record_retry(&self, backoff: std::time::Duration, throttled: bool) {
        self.record_retry_with_cut(backoff, throttled, false);
    }

    /// [`Self::record_retry`], marking the preceding cancelled attempt as a `TailCutLayer` cut
    /// when `tail_cut` is set.
    pub fn record_retry_with_cut(
        &self,
        backoff: std::time::Duration,
        throttled: bool,
        tail_cut: bool,
    ) {
        let start = self.started.elapsed().as_micros() as u64;
        let us = backoff.as_micros() as u64;
        self.with(|d| {
            if d.closed {
                return;
            }
            d.retries += 1;
            d.retry_backoff_us += us;
            if d.retry_waits.len() < MAX_RETRY_WAITS_PER_OP {
                d.retry_waits.push((start, start + us));
            }
            if throttled {
                d.throttled = true;
            }
            if tail_cut
                && let Some(target) = d.requests.iter_mut().rev().find(|r| {
                    (r.status == 0 || r.error.is_some())
                        && !r.detail.as_deref().is_some_and(|det| det.cut)
                })
            {
                let det = target.detail.get_or_insert_with(Default::default);
                det.cut = true;
                det.aborted = true;
                det.temporary = Some(true);
                if det.error_code.is_none() {
                    det.error_code = Some("tail_cut".into());
                }
            }
        });
    }

    /// Hand over everything recorded and close the scope (later requests go to `late`).
    pub fn take(&self) -> OpScopeData {
        self.with(|d| {
            let out = std::mem::take(d);
            d.closed = true;
            out
        })
    }
}

impl OpScopeData {
    /// Add request `r`'s time on the network to `overflow_net`.
    fn note_overflow_span(&mut self, r: &RequestRecord) {
        let s = r.start_offset_us + r.timing.queue_us;
        let e = (r.start_offset_us + r.timing.total_us)
            .saturating_sub(r.timing.stall_us)
            .max(s);
        if e <= s {
            return;
        }
        let v = &mut self.overflow_net;
        if let Some(last) = v.last_mut()
            && s <= last.1
            && e >= last.0
        {
            *last = (last.0.min(s), last.1.max(e));
            return;
        }
        if v.len() >= MAX_OVERFLOW_SPANS {
            // Merge into the last span: the breakdown may count a gap as network time, never
            // lose a request's.
            if let Some(last) = v.last_mut() {
                *last = (last.0.min(s), last.1.max(e));
            }
            return;
        }
        v.push((s, e));
    }
}

/// Executor wrapper capturing the spawning task's [`OpScope`] so that OpenDAL's concurrent
/// reader/writer sub-tasks (`.concurrent(n)`) are attributed to the right logical operation.
pub struct ScopePropagatingExecutor {
    inner: Arc<dyn Execute>,
}

impl ScopePropagatingExecutor {
    pub fn wrap(inner: Executor) -> Executor {
        Executor::with(Self {
            inner: inner.into_inner(),
        })
    }
}

impl ScopePropagatingExecutor {
    /// The task, carrying the spawning task's scope and cache probe.
    fn scoped(&self, f: BoxedStaticFuture<()>) -> BoxedStaticFuture<()> {
        let f = SPAWNED_AT.scope(Instant::now(), f);
        let fut: BoxedStaticFuture<()> = match CACHE_PROBE.try_with(|p| p.clone()).ok() {
            Some(p) => Box::pin(async move { CACHE_PROBE.scope(p, f).await }),
            None => Box::pin(f),
        };
        let Some(scope) = OpScope::current() else {
            return fut;
        };
        let reg = scope.tree.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match reg {
            Some(reg) => {
                let n = scope.subtasks.fetch_add(1, Ordering::Relaxed);
                let root = reg.register(SubTaskKey(scope.id, n), "opendal::background_task");
                Box::pin(async move { root.instrument(CURRENT.scope(scope, fut)).await })
            }
            None => Box::pin(async move { CURRENT.scope(scope, fut).await }),
        }
    }
}

impl Execute for ScopePropagatingExecutor {
    fn execute(&self, f: BoxedStaticFuture<()>) {
        self.inner.execute(self.scoped(f))
    }

    #[cfg(feature = "opendal-0-60")]
    fn try_execute(&self, f: BoxedStaticFuture<()>) -> opendal_core::Result<()> {
        self.inner.try_execute(self.scoped(f))
    }

    // OpenDAL 0.60 asks the executor for timers (RetryLayer's backoff): a wrapper that does not
    // forward them leaves every retry failing with "requires an executor with a timer".
    #[cfg(feature = "opendal-0-60")]
    fn sleep(&self, duration: std::time::Duration) -> Option<BoxedStaticFuture<()>> {
        self.inner.sleep(duration)
    }

    fn timeout(&self) -> Option<BoxedStaticFuture<()>> {
        self.inner.timeout()
    }
}

#[cfg(all(test, feature = "opendal-0-60"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_scope_wrapper_keeps_the_inner_executors_timer() {
        let exec = ScopePropagatingExecutor::wrap(Executor::with(
            opendal_executor_tokio::TokioExecutor::default(),
        ));
        let sleep = exec.inner().sleep(std::time::Duration::from_millis(1));
        assert!(sleep.is_some(), "a retry's backoff needs the timer");
        sleep.unwrap().await;
        let (tx, rx) = tokio::sync::oneshot::channel();
        exec.inner()
            .try_execute(Box::pin(async move {
                let _ = tx.send(());
            }))
            .unwrap();
        rx.await.unwrap();
    }
}
