//! OpenDAL layers that wire oprobe's tracing into an `Operator`:
//! - [`TraceContextLayer`]: installs the tracing HTTP transport (or wraps the installed one) and
//!   a scope-propagating executor;
//! - [`InProcessObserveLayer`]: records backend calls for `memory` / `fs` (no HTTP involved).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use opendal_core::raw::oio;
use opendal_core::raw::*;
use opendal_core::*;

use crate::{
    Api, OpScope, Protocol, Recorder, RequestRecord, RequestTiming, ScopePropagatingExecutor,
};

/// Request extension recording when the request entered the outermost HTTP transport wrapper
/// (before `ConcurrentLimitLayer`'s HTTP semaphore).
#[derive(Clone, Copy, Debug)]
pub struct EnqueuedAt(pub Instant);

#[derive(Clone)]
struct EnqueuedAtTransport {
    inner: HttpTransporter,
}

impl HttpTransport for EnqueuedAtTransport {
    async fn fetch(&self, mut req: http::Request<Buffer>) -> Result<http::Response<HttpBody>> {
        if req.extensions().get::<EnqueuedAt>().is_none() {
            req.extensions_mut().insert(EnqueuedAt(Instant::now()));
        }
        self.inner.fetch(req).await
    }
}

/// Outermost context layer stamping the enqueue timestamp on every HTTP request before outer
/// transport semaphores (`ConcurrentLimitLayer::with_http_concurrent_limit`) acquire their permit.
#[derive(Clone, Default)]
pub struct QueueStampLayer;

impl std::fmt::Debug for QueueStampLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("QueueStampLayer")
    }
}

impl Layer for QueueStampLayer {
    fn apply_context(&self, _srv: Servicer, inner: OperationContext) -> OperationContext {
        let wrapped = HttpTransporter::new(EnqueuedAtTransport {
            inner: inner.http_transport().clone(),
        });
        inner.with_http_transport(wrapped)
    }
}

/// Tells the observed transport beneath it which operator a request belongs to
/// ([`crate::record::ServiceLabels`]), for the layer's exporter.
#[derive(Clone)]
pub(crate) struct ServiceLabelTransport {
    inner: HttpTransporter,
    service: Arc<crate::record::ServiceLabels>,
}

impl ServiceLabelTransport {
    /// Label every request through `inner` with the service of `srv`.
    pub(crate) fn around(inner: HttpTransporter, srv: &Servicer) -> HttpTransporter {
        let info = srv.info();
        HttpTransporter::new(Self {
            inner,
            service: Arc::new(crate::record::ServiceLabels {
                scheme: info.scheme().into(),
                namespace: Arc::from(&*info.name()),
                root: Arc::from(&*info.root()),
            }),
        })
    }
}

impl HttpTransport for ServiceLabelTransport {
    async fn fetch(&self, mut req: http::Request<Buffer>) -> Result<http::Response<HttpBody>> {
        req.extensions_mut().insert(self.service.clone());
        self.inner.fetch(req).await
    }
}

/// On a request its service did not name: the service's signer sent it.
#[derive(Clone, Copy)]
pub(crate) struct SignerRequest;

/// The services that name every storage request they send (OpenDAL's `Operation` and
/// `ServiceOperation`, read in the sources of 0.58 to 0.60) and get credentials through the
/// operator's own transport: a request without a name is a credential one. Any other service's
/// may be a storage request (`webhdfs` names some only, an application's own service maybe
/// none).
const NAMES_ITS_REQUESTS: [&str; 20] = [
    "s3", "r2", "minio", "ceph-rgw", "gcs", "azblob", "azdls", "azfile", "oss", "cos", "cosn",
    "obs", "tos", "b2", "gdrive", "onedrive", "dropbox", "aliyun-drive", "koofr", "seafile",
];

/// Marks the requests of the service's signer for the observed transport beneath it.
#[derive(Clone)]
struct SignerStampTransport {
    inner: HttpTransporter,
}

impl HttpTransport for SignerStampTransport {
    async fn fetch(&self, mut req: http::Request<Buffer>) -> Result<http::Response<HttpBody>> {
        let e = req.extensions();
        if e.get::<Operation>().is_none() && e.get::<ServiceOperation>().is_none() {
            req.extensions_mut().insert(SignerRequest);
        }
        self.inner.fetch(req).await
    }
}

/// Makes the operator's HTTP transport an observed one and propagates [`OpScope`] into
/// OpenDAL's background tasks.
///
/// - [`TraceContextLayer::new`] installs `transport` (oprobe's instrumented client) **in place
///   of** whatever transport the context held: it must be the first layer applied that touches
///   the transport, because a transport installed or wrapped by an earlier layer (a custom
///   client, `ConcurrentLimitLayer::with_http_concurrent_limit`) is not used any more. Layers
///   applied after it wrap it.
/// - [`TraceContextLayer::around_installed`] keeps the transport the context holds and wraps
///   it ([`crate::net::WrappedTransport`]): nothing beneath is replaced.
#[derive(Clone)]
pub struct TraceContextLayer {
    http: Http,
}

#[derive(Clone)]
enum Http {
    /// oprobe's instrumented client replaces the installed transport.
    Own(HttpTransporter),
    /// The installed transport is kept and observed from outside.
    Installed {
        recorder: Arc<Recorder>,
        limiter: Option<Arc<tokio::sync::Semaphore>>,
    },
}

impl std::fmt::Debug for TraceContextLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TraceContextLayer")
    }
}

impl TraceContextLayer {
    pub fn new(transport: impl HttpTransport) -> Self {
        Self {
            http: Http::Own(HttpTransporter::new(transport)),
        }
    }

    /// Observe the transport already installed on the operator instead of replacing it;
    /// `max_inflight` caps the requests in flight through it.
    pub fn around_installed(recorder: Arc<Recorder>, max_inflight: Option<usize>) -> Self {
        Self {
            http: Http::Installed {
                recorder,
                limiter: max_inflight.map(|n| Arc::new(tokio::sync::Semaphore::new(n.max(1)))),
            },
        }
    }

    /// Whether the installed transport is kept ([`Self::around_installed`]).
    pub fn keeps_installed(&self) -> bool {
        matches!(self.http, Http::Installed { .. })
    }
}

impl Layer for TraceContextLayer {
    fn apply_context(&self, srv: Servicer, inner: OperationContext) -> OperationContext {
        let exec = ScopePropagatingExecutor::wrap(inner.executor().clone());
        let transport = match &self.http {
            Http::Own(transport) => transport.clone(),
            Http::Installed { recorder, limiter } => {
                HttpTransporter::new(crate::net::WrappedTransport::new(
                    inner.http_transport().clone(),
                    recorder.clone(),
                    limiter.clone(),
                ))
            }
        };
        let transport = if NAMES_ITS_REQUESTS.contains(&srv.info().scheme()) {
            HttpTransporter::new(SignerStampTransport { inner: transport })
        } else {
            transport
        };
        inner.with_http_transport(transport).with_executor(exec)
    }
}

fn push(
    recorder: &Arc<Recorder>,
    api: Api,
    started: Instant,
    bytes_up: u64,
    bytes_down: u64,
    err: Option<&Error>,
) {
    push_for(recorder, api, started, started.elapsed(), bytes_up, bytes_down, err);
}

/// [`push`], for a call that took `took` since `started` (a stream is also open while the
/// application is busy with what it got: that time is not the backend's).
fn push_for(
    recorder: &Arc<Recorder>,
    api: Api,
    started: Instant,
    took: std::time::Duration,
    bytes_up: u64,
    bytes_down: u64,
    err: Option<&Error>,
) {
    let op = match api {
        Api::GetObject => "read",
        Api::HeadObject => "stat",
        Api::ListObjects => "list",
        Api::DeleteObject => "delete",
        Api::CopyObject => "copy",
        _ => "write",
    };
    push_op_for(recorder, op, api, started, took, bytes_up, bytes_down, err);
}

fn push_op(
    recorder: &Arc<Recorder>,
    operation: &'static str,
    api: Api,
    started: Instant,
    bytes_up: u64,
    bytes_down: u64,
    err: Option<&Error>,
) {
    let took = started.elapsed();
    push_op_for(recorder, operation, api, started, took, bytes_up, bytes_down, err);
}

#[expect(clippy::too_many_arguments)] // what one record holds
fn push_op_for(
    recorder: &Arc<Recorder>,
    operation: &'static str,
    api: Api,
    started: Instant,
    took: std::time::Duration,
    bytes_up: u64,
    bytes_down: u64,
    err: Option<&Error>,
) {
    let scope = OpScope::current();
    let total = took.as_micros() as u64;
    let rec = RequestRecord {
        operation: Some(operation),
        api,
        method: api.label().to_owned(),
        status: match err.map(Error::kind) {
            None => 200,
            Some(ErrorKind::NotFound) => 404,
            Some(ErrorKind::PermissionDenied) => 403,
            Some(ErrorKind::RateLimited) => 429,
            Some(ErrorKind::ConditionNotMatch) => 412,
            Some(ErrorKind::AlreadyExists) => 409,
            #[cfg(not(feature = "opendal-0-58"))]
            Some(ErrorKind::Conflict) => 409,
            Some(ErrorKind::RangeNotSatisfied) => 416,
            Some(_) => 500,
        },
        protocol: Protocol::InProcess,
        reused: true,
        conn_id: 0,
        start_offset_us: scope
            .as_ref()
            .map(|s| started.saturating_duration_since(s.started).as_micros() as u64)
            .unwrap_or(0),
        timing: RequestTiming {
            ttfb_us: total,
            total_us: total,
            ..Default::default()
        },
        bytes_up,
        bytes_down,
        request_id: None,
        retry_after_ms: None,
        error: err.map(|e| e.to_string()),
        remote: None,
        server: None,
        service_op: None,
        service: None,
        tls: None,
        tcp: None,
        // The backend's own error kind and temporary bit (design v7 B6).
        detail: err.map(|e| {
            Box::new(crate::rows::ReqDetail {
                error_code: Some(e.kind().into_static().to_owned()),
                temporary: Some(e.is_temporary()),
                ..Default::default()
            })
        }),
    };
    match scope {
        Some(s) => s.push_request(rec),
        None => recorder.record_unscoped_request(&rec),
    }
}

/// Bottom-most layer for in-process backends: one record per backend call.
#[derive(Clone)]
pub struct InProcessObserveLayer {
    recorder: Arc<Recorder>,
}

impl std::fmt::Debug for InProcessObserveLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InProcessObserveLayer")
    }
}

impl InProcessObserveLayer {
    pub fn new(recorder: Arc<Recorder>) -> Self {
        Self { recorder }
    }
}

impl Layer for InProcessObserveLayer {
    fn apply_service(&self, inner: Servicer) -> Servicer {
        Arc::new(ObserveService {
            inner,
            recorder: self.recorder.clone(),
        })
    }
}

#[derive(Clone)]
struct ObserveService {
    inner: Servicer,
    recorder: Arc<Recorder>,
}

impl std::fmt::Debug for ObserveService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ObserveService")
    }
}

impl Service for ObserveService {
    type Reader = ObserveReader;
    type Writer = ObserveWriter;
    type Lister = ObserveLister;
    type Deleter = ObserveDeleter;
    type Copier = ObserveCopier;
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
        let t = Instant::now();
        let r = self.inner.create_dir(ctx, path, args).await;
        push_op(
            &self.recorder,
            "create_dir",
            Api::PutObject,
            t,
            0,
            0,
            r.as_ref().err(),
        );
        r
    }

    fn read(&self, ctx: &OperationContext, path: &str, args: OpRead) -> Result<Self::Reader> {
        Ok(ObserveReader {
            inner: self.inner.read(ctx, path, args)?,
            recorder: self.recorder.clone(),
        })
    }

    fn write(&self, ctx: &OperationContext, path: &str, args: OpWrite) -> Result<Self::Writer> {
        Ok(ObserveWriter {
            inner: self.inner.write(ctx, path, args)?,
            recorder: self.recorder.clone(),
            started: None,
            bytes: 0,
        })
    }

    fn copy(
        &self,
        ctx: &OperationContext,
        from: &str,
        to: &str,
        args: OpCopy,
        #[cfg(feature = "opendal-0-58")] opts: opendal_core::raw::OpCopier,
    ) -> Result<Self::Copier> {
        Ok(ObserveCopier {
            inner: copy!(self.inner, ctx, from, to, args, opts)?,
            recorder: self.recorder.clone(),
            started: None,
            bytes: 0,
            done: false,
        })
    }

    #[cfg(not(feature = "opendal-0-58"))]
    fn compose(&self, ctx: &OperationContext, to: &str, args: opendal_core::raw::OpCompose) -> Result<Self::Composer> {
        self.inner.compose(ctx, to, args)
    }

    async fn rename(
        &self,
        ctx: &OperationContext,
        from: &str,
        to: &str,
        args: OpRename,
    ) -> Result<RpRename> {
        let t = Instant::now();
        let r = self.inner.rename(ctx, from, to, args).await;
        push_op(
            &self.recorder,
            "rename",
            Api::CopyObject,
            t,
            0,
            0,
            r.as_ref().err(),
        );
        r
    }

    #[cfg(not(feature = "opendal-0-58"))]
    async fn restore(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: opendal_core::raw::OpRestore,
    ) -> Result<opendal_core::raw::RpRestore> {
        self.inner.restore(ctx, path, args).await
    }

    async fn stat(&self, ctx: &OperationContext, path: &str, args: OpStat) -> Result<RpStat> {
        let t = Instant::now();
        let r = self.inner.stat(ctx, path, args).await;
        push(&self.recorder, Api::HeadObject, t, 0, 0, r.as_ref().err());
        r
    }

    fn delete(&self, ctx: &OperationContext) -> Result<Self::Deleter> {
        Ok(ObserveDeleter {
            inner: self.inner.delete(ctx)?,
            recorder: self.recorder.clone(),
        })
    }

    fn list(&self, ctx: &OperationContext, path: &str, args: OpList) -> Result<Self::Lister> {
        Ok(ObserveLister {
            inner: self.inner.list(ctx, path, args)?,
            recorder: self.recorder.clone(),
            started: None,
            done: false,
        })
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

pub struct ObserveReader {
    inner: oio::Reader,
    recorder: Arc<Recorder>,
}

impl oio::Read for ObserveReader {
    #[cfg(feature = "opendal-0-60")]
    fn check_range(&self, range: BytesRange) -> Result<()> {
        self.inner.check_range(range)
    }

    async fn open(&self, range: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
        let t = Instant::now();
        let (rp, stream) = match self.inner.open(range).await {
            Ok(v) => v,
            Err(e) => {
                push(&self.recorder, Api::GetObject, t, 0, 0, Some(&e));
                return Err(e);
            }
        };
        Ok((
            rp,
            Box::new(ObserveStream {
                inner: stream,
                recorder: self.recorder.clone(),
                started: Some(t),
                took: t.elapsed(),
                bytes: 0,
            }) as Box<dyn oio::ReadStreamDyn>,
        ))
    }

    async fn read(&self, range: BytesRange) -> Result<(RpRead, Buffer)> {
        let t = Instant::now();
        let r = self.inner.read(range).await;
        let n = r.as_ref().map(|(_, b)| b.len() as u64).unwrap_or(0);
        push(&self.recorder, Api::GetObject, t, 0, n, r.as_ref().err());
        r
    }
}

/// The stream of an in-process read, handed on as it is read: its record is made when it ends,
/// fails or is dropped. (1.6.0 read it to its end before returning it, so a traced `fs`
/// operator held every file it streamed in memory.)
struct ObserveStream {
    inner: Box<dyn oio::ReadStreamDyn>,
    recorder: Arc<Recorder>,
    /// Until the record is made.
    started: Option<Instant>,
    /// Time inside the backend: opening, and each read.
    took: std::time::Duration,
    bytes: u64,
}

impl ObserveStream {
    fn record(&mut self, err: Option<&Error>) {
        if let Some(t) = self.started.take() {
            push_for(&self.recorder, Api::GetObject, t, self.took, 0, self.bytes, err);
        }
    }
}

impl oio::ReadStream for ObserveStream {
    async fn read(&mut self) -> Result<Buffer> {
        let t = Instant::now();
        let r = self.inner.read_dyn().await;
        self.took += t.elapsed();
        match &r {
            Ok(b) if b.is_empty() => self.record(None),
            Ok(b) => self.bytes += b.len() as u64,
            Err(e) => self.record(Some(e)),
        }
        r
    }
}

impl Drop for ObserveStream {
    fn drop(&mut self) {
        self.record(None);
    }
}

pub struct ObserveWriter {
    inner: oio::Writer,
    recorder: Arc<Recorder>,
    started: Option<Instant>,
    bytes: u64,
}

impl oio::Write for ObserveWriter {
    async fn write(&mut self, bs: Buffer) -> Result<()> {
        self.started.get_or_insert_with(Instant::now);
        self.bytes += bs.len() as u64;
        self.inner.write(bs).await
    }

    #[cfg(not(feature = "opendal-0-58"))]
    async fn copy_from(&mut self, path: &str, args: OpRead, range: BytesRange) -> Result<()> {
        self.inner.copy_from(path, args, range).await
    }

    async fn close(&mut self) -> Result<Metadata> {
        let t = *self.started.get_or_insert_with(Instant::now);
        let r = self.inner.close().await;
        push(
            &self.recorder,
            Api::PutObject,
            t,
            self.bytes,
            0,
            r.as_ref().err(),
        );
        r
    }

    async fn abort(&mut self) -> Result<()> {
        self.inner.abort().await
    }
}

pub struct ObserveLister {
    inner: oio::Lister,
    recorder: Arc<Recorder>,
    started: Option<Instant>,
    done: bool,
}

impl oio::List for ObserveLister {
    async fn next(&mut self) -> Result<Option<oio::Entry>> {
        let t = *self.started.get_or_insert_with(Instant::now);
        let r = self.inner.next().await;
        if !self.done && !matches!(r, Ok(Some(_))) {
            self.done = true;
            push(&self.recorder, Api::ListObjects, t, 0, 0, r.as_ref().err());
        }
        r
    }
}

pub struct ObserveDeleter {
    inner: oio::Deleter,
    recorder: Arc<Recorder>,
}

impl oio::Delete for ObserveDeleter {
    async fn delete(&mut self, path: &str, args: OpDelete) -> Result<()> {
        let t = Instant::now();
        let r = self.inner.delete(path, args).await;
        push(&self.recorder, Api::DeleteObject, t, 0, 0, r.as_ref().err());
        r
    }

    async fn close(&mut self) -> Result<()> {
        self.inner.close().await
    }
}

pub struct ObserveCopier {
    inner: oio::Copier,
    recorder: Arc<Recorder>,
    started: Option<Instant>,
    bytes: u64,
    done: bool,
}

impl oio::Copy for ObserveCopier {
    async fn next(&mut self) -> Result<Option<usize>> {
        let t = *self.started.get_or_insert_with(Instant::now);
        let r = self.inner.next().await;
        match &r {
            Ok(Some(n)) => self.bytes += *n as u64,
            Ok(None) => {}
            Err(e) if !self.done => {
                self.done = true;
                push(&self.recorder, Api::CopyObject, t, self.bytes, 0, Some(e));
            }
            Err(_) => {}
        }
        r
    }

    async fn close(&mut self) -> Result<Metadata> {
        let t = *self.started.get_or_insert_with(Instant::now);
        let r = self.inner.close().await;
        if !self.done {
            self.done = true;
            push(
                &self.recorder,
                Api::CopyObject,
                t,
                self.bytes,
                0,
                r.as_ref().err(),
            );
        }
        r
    }

    async fn abort(&mut self) -> Result<()> {
        self.inner.abort().await
    }
}

/// Observes a local cache layer (`CacheLayer`, …) placed beneath it:
/// `op.layer(trace).layer(CacheLayer::new(cache)?).layer(handle.cache_layer())`.
///
/// A read or stat answered without issuing any backend request counts as a cache hit
/// (`cache_hits`, `cache_hit_bytes`, `cache_lookup_us`); one that issues backend requests
/// counts as a cache miss (`cache_lookups` only) and groups the cache layer's internal `stat`
/// + full-object fetch into a single logical read operation so `overread_ratio` stays exact.
#[derive(Clone)]
pub struct CacheObserveLayer {
    recorder: Arc<Recorder>,
    linker: Arc<crate::observe::Linker>,
}

impl std::fmt::Debug for CacheObserveLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CacheObserveLayer")
    }
}

impl CacheObserveLayer {
    pub fn new(recorder: Arc<Recorder>) -> Self {
        Self {
            recorder,
            linker: Arc::new(crate::observe::Linker::default()),
        }
    }

    pub(crate) fn with_linker(
        recorder: Arc<Recorder>,
        linker: Arc<crate::observe::Linker>,
    ) -> Self {
        Self { recorder, linker }
    }
}

impl Layer for CacheObserveLayer {
    fn apply_service(&self, inner: Servicer) -> Servicer {
        self.recorder.set_cache_enabled(true);
        let probe_srv: Servicer = Arc::new(CacheObserveService {
            inner,
            fetches: self.recorder.cache_fetches().clone(),
        });
        // Wrap with OperationObserveLayer so standalone embedders get full ReadGroup coalescing
        // and Linker retry attribution, while calls already inside an outer `OpScope` pass
        // straight through without nesting.
        crate::observe::OperationObserveLayer::new(self.recorder.clone(), self.linker.clone())
            .apply_service(probe_srv)
    }

    fn apply_context(&self, srv: Servicer, inner: OperationContext) -> OperationContext {
        QueueStampLayer.apply_context(srv, inner)
    }
}

#[derive(Clone)]
struct CacheObserveService {
    inner: Servicer,
    fetches: Arc<crate::scope::CacheFetches>,
}

impl std::fmt::Debug for CacheObserveService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CacheObserveService")
    }
}

impl Service for CacheObserveService {
    type Reader = CacheObserveReader;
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

    fn read(&self, ctx: &OperationContext, path: &str, args: OpRead) -> Result<Self::Reader> {
        Ok(CacheObserveReader {
            inner: self.inner.read(ctx, path, args)?,
            fetches: self.fetches.clone(),
            key: crate::scope::cache_key(&self.inner.info(), path),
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
        #[cfg(feature = "opendal-0-58")] opts: opendal_core::raw::OpCopier,
    ) -> Result<Self::Copier> {
        copy!(self.inner, ctx, from, to, args, opts)
    }

    #[cfg(not(feature = "opendal-0-58"))]
    fn compose(&self, ctx: &OperationContext, to: &str, args: opendal_core::raw::OpCompose) -> Result<Self::Composer> {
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
        args: opendal_core::raw::OpRestore,
    ) -> Result<opendal_core::raw::RpRestore> {
        self.inner.restore(ctx, path, args).await
    }

    async fn stat(&self, ctx: &OperationContext, path: &str, args: OpStat) -> Result<RpStat> {
        let Some(scope) = OpScope::current() else {
            return self.inner.stat(ctx, path, args).await;
        };
        let t0 = Instant::now();
        let probe = Arc::new(AtomicU64::new(0));
        let key = crate::scope::cache_key(&self.inner.info(), path);
        let _waiting = self.fetches.register(key, scope.clone(), probe.clone());
        let r = crate::scope::with_cache_probe(probe.clone(), self.inner.stat(ctx, path, args))
            .await;
        if r.is_ok() {
            let hit = probe.load(Ordering::Acquire) == 0;
            let us = if hit {
                t0.elapsed().as_micros() as u64
            } else {
                0
            };
            scope.record_cache_lookup(hit, 0, us);
        }
        r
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

pub struct CacheObserveReader {
    inner: oio::Reader,
    fetches: Arc<crate::scope::CacheFetches>,
    key: String,
}

impl oio::Read for CacheObserveReader {
    #[cfg(feature = "opendal-0-60")]
    fn check_range(&self, range: BytesRange) -> Result<()> {
        self.inner.check_range(range)
    }

    async fn open(&self, range: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
        let Some(scope) = OpScope::current() else {
            return self.inner.open(range).await;
        };
        let t0 = Instant::now();
        let probe = Arc::new(AtomicU64::new(0));
        let waiting = self
            .fetches
            .register(self.key.clone(), scope.clone(), probe.clone());
        let (rp, stream) =
            crate::scope::with_cache_probe(probe.clone(), self.inner.open(range)).await?;
        drop(waiting);
        Ok((
            rp,
            Box::new(CacheObserveStream {
                inner: Some(stream),
                scope,
                probe,
                t0,
                bytes: 0,
                finished: false,
            }) as Box<dyn oio::ReadStreamDyn>,
        ))
    }

    async fn read(&self, range: BytesRange) -> Result<(RpRead, Buffer)> {
        let Some(scope) = OpScope::current() else {
            return self.inner.read(range).await;
        };
        let t0 = Instant::now();
        let probe = Arc::new(AtomicU64::new(0));
        let waiting = self
            .fetches
            .register(self.key.clone(), scope.clone(), probe.clone());
        let r = crate::scope::with_cache_probe(probe.clone(), self.inner.read(range)).await;
        drop(waiting);
        if let Ok((_, ref b)) = r {
            let hit = probe.load(Ordering::Acquire) == 0;
            let us = if hit {
                t0.elapsed().as_micros() as u64
            } else {
                0
            };
            scope.record_cache_lookup(hit, b.len() as u64, us);
        }
        r
    }
}

pub struct CacheObserveStream {
    inner: Option<Box<dyn oio::ReadStreamDyn>>,
    scope: Arc<OpScope>,
    probe: Arc<AtomicU64>,
    t0: Instant,
    bytes: u64,
    finished: bool,
}

impl CacheObserveStream {
    fn finish(&mut self, ok: bool) {
        if self.finished {
            return;
        }
        self.finished = true;
        if ok {
            let hit = self.probe.load(Ordering::Acquire) == 0;
            let us = if hit {
                self.t0.elapsed().as_micros() as u64
            } else {
                0
            };
            self.scope.record_cache_lookup(hit, self.bytes, us);
        }
    }
}

impl oio::ReadStream for CacheObserveStream {
    async fn read(&mut self) -> Result<Buffer> {
        let Some(inner) = self.inner.as_mut() else {
            return Ok(Buffer::new());
        };
        // Read again after an error: the stream beneath answers (`RetryLayer`'s resumes).
        let r = crate::scope::with_cache_probe(self.probe.clone(), inner.read_dyn()).await;
        match &r {
            Ok(b) if b.is_empty() => {
                drop(self.inner.take());
                self.finish(true);
            }
            Ok(b) => self.bytes += b.len() as u64,
            Err(_) => self.finish(false),
        }
        r
    }
}

impl Drop for CacheObserveStream {
    fn drop(&mut self) {
        // Drop `self.inner` inside `with_cache_probe_sync` BEFORE inspecting `self.probe` so any
        // aborted `TimedResponseBody` emits its backend request first instead of misclassifying a
        // cancelled miss as a hit.
        if let Some(inner) = self.inner.take() {
            crate::scope::with_cache_probe_sync(self.probe.clone(), || drop(inner));
        }
        self.finish(true);
    }
}

/// Placed beneath a cache layer: a call that arrives without an operation, on a path a cache
/// lookup waits for, is that lookup's fetch, run on the cache's own task
/// (the recorder's cache-fetch registry, 9.10 T1). It runs in the lookup's operation, and its
/// backend requests mark the lookup a miss.
#[derive(Clone)]
pub struct CacheFetchLayer {
    fetches: Arc<crate::scope::CacheFetches>,
}

impl std::fmt::Debug for CacheFetchLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CacheFetchLayer")
    }
}

impl CacheFetchLayer {
    pub fn new(recorder: &Recorder) -> Self {
        Self {
            fetches: recorder.cache_fetches().clone(),
        }
    }
}

impl Layer for CacheFetchLayer {
    fn apply_service(&self, inner: Servicer) -> Servicer {
        Arc::new(CacheFetchService {
            inner,
            fetches: self.fetches.clone(),
        })
    }
}

#[derive(Clone)]
struct CacheFetchService {
    inner: Servicer,
    fetches: Arc<crate::scope::CacheFetches>,
}

impl std::fmt::Debug for CacheFetchService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CacheFetchService")
    }
}

impl CacheFetchService {
    /// The lookup a call on `path` fetches for, when it runs outside any operation.
    fn adopt(&self, path: &str) -> Option<Adopted> {
        if self.fetches.idle() || OpScope::current().is_some() {
            return None;
        }
        self.fetches
            .adopt(&crate::scope::cache_key(&self.inner.info(), path))
    }
}

impl Service for CacheFetchService {
    type Reader = CacheFetchReader;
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

    fn read(&self, ctx: &OperationContext, path: &str, args: OpRead) -> Result<Self::Reader> {
        Ok(CacheFetchReader {
            adopted: self.adopt(path),
            inner: self.inner.read(ctx, path, args)?,
            fetches: self.fetches.clone(),
            key: crate::scope::cache_key(&self.inner.info(), path),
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
        #[cfg(feature = "opendal-0-58")] opts: opendal_core::raw::OpCopier,
    ) -> Result<Self::Copier> {
        copy!(self.inner, ctx, from, to, args, opts)
    }

    #[cfg(not(feature = "opendal-0-58"))]
    fn compose(&self, ctx: &OperationContext, to: &str, args: opendal_core::raw::OpCompose) -> Result<Self::Composer> {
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
        args: opendal_core::raw::OpRestore,
    ) -> Result<opendal_core::raw::RpRestore> {
        self.inner.restore(ctx, path, args).await
    }

    async fn stat(&self, ctx: &OperationContext, path: &str, args: OpStat) -> Result<RpStat> {
        match self.adopt(path) {
            Some((scope, probe, _fetching)) => {
                crate::scope::in_fetch(scope, probe, self.inner.stat(ctx, path, args)).await
            }
            None => self.inner.stat(ctx, path, args).await,
        }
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

/// An adopted fetch: the lookup's operation and probe, and the fetch held in flight.
type Adopted = (
    Arc<OpScope>,
    Arc<AtomicU64>,
    Arc<crate::scope::FetchInFlight>,
);

pub struct CacheFetchReader {
    inner: oio::Reader,
    adopted: Option<Adopted>,
    fetches: Arc<crate::scope::CacheFetches>,
    key: String,
}

impl CacheFetchReader {
    /// A fetch in an operation's own scope, held in flight while it reads
    /// ([`crate::scope::CacheFetches::in_scope`]).
    fn in_scope(&self) -> Option<Arc<crate::scope::FetchInFlight>> {
        if self.fetches.idle() || OpScope::current().is_none() {
            return None;
        }
        self.fetches.in_scope(&self.key)
    }
}

impl oio::Read for CacheFetchReader {
    #[cfg(feature = "opendal-0-60")]
    fn check_range(&self, range: BytesRange) -> Result<()> {
        self.inner.check_range(range)
    }

    async fn open(&self, range: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
        let Some((scope, probe, fetching)) = self.adopted.clone() else {
            let Some(fetching) = self.in_scope() else {
                return self.inner.open(range).await;
            };
            let (rp, stream) = self.inner.open(range).await?;
            return Ok((
                rp,
                Box::new(InScopeFetchStream {
                    inner: stream,
                    _fetching: fetching,
                }) as Box<dyn oio::ReadStreamDyn>,
            ));
        };
        let (rp, stream) =
            crate::scope::in_fetch(scope.clone(), probe.clone(), self.inner.open(range)).await?;
        Ok((
            rp,
            Box::new(CacheFetchStream {
                inner: stream,
                scope,
                probe,
                _fetching: fetching,
            }) as Box<dyn oio::ReadStreamDyn>,
        ))
    }

    async fn read(&self, range: BytesRange) -> Result<(RpRead, Buffer)> {
        match self.adopted.clone() {
            Some((scope, probe, _fetching)) => {
                crate::scope::in_fetch(scope, probe, self.inner.read(range)).await
            }
            None => {
                let _fetching = self.in_scope();
                self.inner.read(range).await
            }
        }
    }
}

/// The body of a fetch in an operation's own scope: in flight while it streams.
pub struct InScopeFetchStream {
    inner: Box<dyn oio::ReadStreamDyn>,
    _fetching: Arc<crate::scope::FetchInFlight>,
}

impl oio::ReadStream for InScopeFetchStream {
    async fn read(&mut self) -> Result<Buffer> {
        self.inner.read_dyn().await
    }
}

pub struct CacheFetchStream {
    inner: Box<dyn oio::ReadStreamDyn>,
    scope: Arc<OpScope>,
    probe: Arc<AtomicU64>,
    /// The fetch stays in flight while its body streams.
    _fetching: Arc<crate::scope::FetchInFlight>,
}

impl oio::ReadStream for CacheFetchStream {
    async fn read(&mut self) -> Result<Buffer> {
        crate::scope::in_fetch(self.scope.clone(), self.probe.clone(), self.inner.read_dyn())
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::FailureCode;

    /// An in-process backend's failure keeps OpenDAL's kind and temporary bit (design v7 B6).
    #[test]
    fn in_process_failures_keep_their_kind() {
        let rec = Recorder::always_on(100);
        let t = Instant::now();
        let exists = Error::new(ErrorKind::AlreadyExists, "exists");
        push(&rec, Api::PutObject, t, 1, 0, Some(&exists));
        let busy = Error::new(ErrorKind::RateLimited, "busy").set_temporary();
        push(&rec, Api::GetObject, t, 0, 0, Some(&busy));
        let range = Error::new(ErrorKind::RangeNotSatisfied, "range");
        push(&rec, Api::GetObject, t, 0, 0, Some(&range));
        let rows = rec.take_trace();
        let got: Vec<(Option<FailureCode>, Option<bool>)> = rows
            .reqs
            .iter()
            .map(|r| (r.error_code, r.detail.as_ref().and_then(|d| d.temporary)))
            .collect();
        assert_eq!(got.len(), 3);
        for want in [
            (Some(FailureCode::StorageAlreadyExists), Some(false)),
            (Some(FailureCode::StorageThrottled), Some(true)),
            (Some(FailureCode::StorageRangeNotSatisfied), Some(false)),
        ] {
            assert!(got.contains(&want), "{want:?} in {got:?}");
        }
    }

    /// Whatever writes an error text, the record loses its URL credentials when it is
    /// captured: in an operation's scope or outside one, before any exporter, row or file
    /// (9.1 stored a backend's error text as it came).
    #[test]
    fn captured_errors_never_keep_a_urls_credentials() {
        struct Seen(std::sync::Mutex<Vec<String>>);
        impl crate::Exporter for Seen {
            fn on_request(&self, r: &RequestRecord) {
                self.0.lock().unwrap().extend(r.error.clone());
            }
        }
        let rec = Recorder::always_on(100);
        let seen = Arc::new(Seen(std::sync::Mutex::new(Vec::new())));
        rec.set_exporter(seen.clone());
        let leaky = Error::new(
            ErrorKind::Unexpected,
            "GET https://user:PASSWORD@b.example/k?X-Amz-Expires=60&X-Amz-Signature=SIGNATURE failed",
        );
        // Outside any operation.
        push(&rec, Api::GetObject, Instant::now(), 0, 0, Some(&leaky));
        // In an operation's scope.
        let scope = OpScope::new(true);
        scope.sync_run(|| push(&rec, Api::GetObject, Instant::now(), 0, 0, Some(&leaky)));
        let scoped = scope.take().requests;

        let rows = rec.take_trace();
        let mut texts: Vec<String> = seen.0.lock().unwrap().clone();
        texts.extend(rows.reqs.iter().filter_map(|r| r.error.clone()));
        texts.extend(scoped.iter().filter_map(|r| r.error.clone()));
        assert_eq!(texts.len(), 3, "{texts:?}");
        for text in &texts {
            // In an operation's scope the key is hashed like any URL path (9.9 K1); the
            // query's expiry stays either way.
            assert!(text.contains("GET https://b.example/"), "{text}");
            assert!(text.contains("?X-Amz-Expires=60 failed"), "{text}");
            assert!(!text.contains("SIGNATURE") && !text.contains("PASSWORD"), "{text}");
        }
    }
}

