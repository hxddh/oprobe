//! The lab's S3 API: the object store, the request faults of [`super::faults::REQUEST_FAULTS`]
//! applied to every request, then one handler per operation.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use http::{Method, Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::Incoming;

use super::{LabConfig, LabLimits, MultipartCounters, PartFault, PartFaultKind, caps, faults};

#[derive(Clone)]
pub(super) struct StoredObject {
    pub(super) data: Bytes,
    pub(super) etag: String,
    pub(super) content_type: Option<String>,
    /// `x-amz-meta-*` headers (lower-case names, as received).
    pub(super) meta: Vec<(String, String)>,
    /// Base64 CRC32C the client sent (`x-amz-checksum-crc32c`).
    checksum_crc32c: Option<String>,
    pub(super) last_modified: std::time::SystemTime,
}

impl StoredObject {
    pub(super) fn new(data: Bytes, etag: String) -> Self {
        Self {
            data,
            etag,
            content_type: None,
            meta: Vec::new(),
            checksum_crc32c: None,
            last_modified: std::time::SystemTime::now(),
        }
    }

    /// Object headers of GET/HEAD responses.
    fn headers(&self, mut b: http::response::Builder, checksum: bool) -> http::response::Builder {
        b = b
            .header("etag", &self.etag)
            .header("last-modified", httpdate::fmt_http_date(self.last_modified));
        if let Some(ct) = &self.content_type {
            b = b.header("content-type", ct);
        }
        for (k, v) in &self.meta {
            b = b.header(k.as_str(), v.as_str());
        }
        if checksum && let Some(c) = &self.checksum_crc32c {
            b = b.header("x-amz-checksum-crc32c", c);
        }
        b
    }
}

/// Base64 (standard alphabet, padded).
fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// S3's `x-amz-checksum-crc32c` value of `data`.
pub(crate) fn crc32c_b64(data: &[u8]) -> String {
    base64(&crate::util::crc32c(data).to_be_bytes())
}

/// An `If-Match` / `If-None-Match` value matches `etag` (`*`, or a list of quoted tags).
fn etag_matches(cond: &str, etag: &str) -> bool {
    let bare = |s: &str| {
        s.trim()
            .trim_start_matches("W/")
            .trim_matches('"')
            .to_owned()
    };
    cond.split(',')
        .any(|c| c.trim() == "*" || bare(c) == bare(etag))
}

fn s3_error(status: StatusCode, code: &str, msg: &str, req_id: &str) -> Response<BoxBody> {
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <Error><Code>{code}</Code><Message>{}</Message><RequestId>{req_id}</RequestId></Error>",
        xml_escape(msg)
    );
    Response::builder()
        .status(status)
        .header("content-type", "application/xml")
        .header("x-amz-request-id", req_id)
        .body(full_body(xml))
        .unwrap()
}

pub(super) struct MultipartUploadState {
    pub(super) bucket: String,
    pub(super) key: String,
    pub(super) parts: BTreeMap<usize, Bytes>,
    pub(super) meta: Vec<(String, String)>,
    pub(super) content_type: Option<String>,
}

const MAX_COMPLETED_UPLOADS: usize = 1024;

/// Multipart uploads open at once at most. An upload with no part holds no bytes, so the
/// store's byte cap does not bound how many are created and never completed (v11.1 review);
/// more are refused like a full store.
pub(super) const MAX_OPEN_UPLOADS: usize = 4096;

#[derive(Default)]
pub(super) struct CompletedUploads {
    pub(super) order: std::collections::VecDeque<String>,
    pub(super) by_id: HashMap<String, String>,
}

impl CompletedUploads {
    fn insert(&mut self, id: String, xml: String) {
        if !self.by_id.contains_key(&id) {
            if self.order.len() >= MAX_COMPLETED_UPLOADS
                && let Some(evicted) = self.order.pop_front()
            {
                self.by_id.remove(&evicted);
            }
            self.order.push_back(id.clone());
        }
        self.by_id.insert(id, xml);
    }

    fn get(&self, id: &str) -> Option<&String> {
        self.by_id.get(id)
    }
}

pub(super) struct S3Store {
    pub(super) objects: RwLock<BTreeMap<String, StoredObject>>,
    pub(super) uploads: RwLock<HashMap<String, MultipartUploadState>>,
    pub(super) completed_uploads: RwLock<CompletedUploads>,
    pub(super) multipart: MultipartCounters,
    pub(super) req_seq: AtomicU64,
    /// Object GETs served (for [`LabConfig::get_stall`]).
    pub(super) get_seq: AtomicU64,
    pub(super) upload_seq: AtomicU64,
    pub(super) active_inflight: AtomicUsize,
    pub(super) peak_inflight: AtomicUsize,
    pub(super) emitted_throttles: AtomicU64,
    pub(super) faults: RwLock<LabConfig>,
    pub(super) limits: faults::LimitState,
    /// Body, store and connection caps (`caps`).
    pub(super) caps: LabLimits,
    pub(super) usage: caps::StoreUsage,
}

impl S3Store {
    /// An empty store serving `faults` within `caps`.
    pub(super) fn new(faults: LabConfig, caps: LabLimits) -> Self {
        Self {
            objects: RwLock::new(BTreeMap::new()),
            uploads: RwLock::new(HashMap::new()),
            completed_uploads: RwLock::new(CompletedUploads::default()),
            multipart: MultipartCounters::default(),
            req_seq: AtomicU64::new(0),
            get_seq: AtomicU64::new(0),
            upload_seq: AtomicU64::new(0),
            active_inflight: AtomicUsize::new(0),
            peak_inflight: AtomicUsize::new(0),
            emitted_throttles: AtomicU64::new(0),
            faults: RwLock::new(faults),
            limits: faults::LimitState::default(),
            caps,
            usage: caps::StoreUsage::default(),
        }
    }
}

pub(super) type BoxBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

pub(super) fn full_body(bytes: impl Into<Bytes>) -> BoxBody {
    Full::new(bytes.into()).boxed()
}

pub(super) fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query_map(query: Option<&str>) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(q) = query else {
        return map;
    };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        match pair.split_once('=') {
            Some((k, v)) => {
                map.insert(percent_decode(k), percent_decode(v));
            }
            None => {
                map.insert(percent_decode(pair), String::new());
            }
        }
    }
    map
}

fn xml_unescape(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "amp" => Some('&'),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

pub(super) fn extract_xml_tag_values(xml: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        if let Some(end) = after.find(&close) {
            out.push(xml_unescape(after[..end].trim()));
            rest = &after[end + close.len()..];
        } else {
            break;
        }
    }
    out
}

/// What a GET's `Range` header asks of an object of `total_len` bytes.
#[derive(Debug, PartialEq)]
enum RangeAsk {
    /// No range, or one that does not parse (another unit, a reversed range, no numbers): the
    /// whole object, `200`, as RFC 9110 §14.2 says and S3 does.
    Whole,
    /// Bytes `start..=end`, `206`.
    Part(usize, usize),
    /// A valid range that selects nothing (it starts past the end, or an empty suffix): `416`.
    Unsatisfiable,
}

fn parse_http_range_header(hdr: &str, total_len: usize) -> RangeAsk {
    let parse = || -> Option<RangeAsk> {
        let spec = hdr.trim().strip_prefix("bytes=")?;
        let first_range = spec.split(',').next()?.trim();
        let (start_s, end_s) = first_range.split_once('-')?;
        let (start_s, end_s) = (start_s.trim(), end_s.trim());
        if start_s.is_empty() {
            let suffix: usize = end_s.parse().ok()?;
            if suffix == 0 || total_len == 0 {
                return Some(RangeAsk::Unsatisfiable);
            }
            return Some(RangeAsk::Part(
                total_len.saturating_sub(suffix),
                total_len - 1,
            ));
        }
        let start: usize = start_s.parse().ok()?;
        let end = if end_s.is_empty() {
            None
        } else {
            Some(end_s.parse::<usize>().ok()?)
        };
        if end.is_some_and(|end| end < start) {
            return None;
        }
        if start >= total_len {
            return Some(RangeAsk::Unsatisfiable);
        }
        let end = end.map_or(total_len - 1, |e| e.min(total_len - 1));
        Some(RangeAsk::Part(start, end))
    };
    parse().unwrap_or(RangeAsk::Whole)
}

struct ServerInflightGuard {
    pub(super) store: Arc<S3Store>,
}

impl Drop for ServerInflightGuard {
    fn drop(&mut self) {
        self.store.active_inflight.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A response body that holds its request's [`ServerInflightGuard`] until the body is sent
/// (or dropped): a request is in flight while its body streams. 9.3.5 released it with the
/// response headers, so a large shaped GET left room for another request under
/// `max_inflight_before_503`, and the in-flight labs throttled less than they said.
struct InflightBody {
    pub(super) inner: BoxBody,
    pub(super) _guard: ServerInflightGuard,
}

impl http_body::Body for InflightBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<std::result::Result<http_body::Frame<Bytes>, Infallible>>> {
        std::pin::Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

async fn build_shaped_body(
    payload: Bytes,
    bandwidth_kib_s: Option<u64>,
    aggregate: Option<(Arc<S3Store>, u64)>,
) -> BoxBody {
    let rate_kib = bandwidth_kib_s.filter(|&r| r > 0);
    let aggregate = aggregate.filter(|a| a.1 > 0);
    if rate_kib.is_none() && aggregate.is_none() {
        return full_body(payload);
    }
    if payload.len() <= 16_384 && aggregate.is_none() {
        return full_body(payload);
    }
    let chunk_size = 32 * 1024_usize;
    let bytes_per_s = rate_kib.map(|rate_kib| rate_kib as f64 * 1024.0);

    // The per-stream cap paces against a clock of its own: each chunk is due when the one
    // before it was, plus that one's time. Sleeping a chunk's time after each chunk added every
    // timer overshoot, and the stream drifted below its cap (v11.1 review: `lab://lossy` under
    // 4 MiB/s). A stream whose reader paused banks no credit beyond 50 ms, like the shared
    // budget ([`faults::LimitState::pace_bytes`]).
    let stream = futures::stream::unfold(
        (payload, 0_usize, None::<tokio::time::Instant>),
        move |(buf, pos, next)| {
            let aggregate = aggregate.clone();
            async move {
                if pos >= buf.len() {
                    return None;
                }
                let end = (pos + chunk_size).min(buf.len());
                let slice = buf.slice(pos..end);
                if aggregate.is_some() && pos > 0 {
                    // The streams take turns: after a stall the budget holds credit, and the
                    // stream that woke first sent its whole body on it, one after another.
                    tokio::task::yield_now().await;
                }
                let now = tokio::time::Instant::now();
                let floor = now.checked_sub(Duration::from_millis(50)).unwrap_or(now);
                let mut due = next.map_or(now, |t| t.max(floor));
                let next = bytes_per_s
                    .map(|rate| due + Duration::from_secs_f64(slice.len() as f64 / rate));
                if let Some((store, kib)) = &aggregate {
                    // The shared budget paces every stream together: the wait is the later of
                    // the two caps.
                    let shared =
                        store
                            .limits
                            .pace_bytes(slice.len(), *kib, std::time::Instant::now());
                    due = due.max(now + shared);
                }
                if due > now {
                    tokio::time::sleep_until(due).await;
                }
                Some((Ok::<_, Infallible>(Frame::data(slice)), (buf, end, next)))
            }
        },
    );
    StreamBody::new(stream).boxed()
}

/// The whole body of an upload, read no faster than `kib_s` (none: at once). Frames are taken
/// as they come and the next is awaited only once the bytes so far are due, so the client's
/// send backs up behind the server's reads.
///
/// `Err` when the body did not arrive whole (the client went away, a stream was reset): the
/// caller stores nothing (v11.1 review L2: an empty or truncated body was stored over the
/// object). Its length was admitted from `Content-Length` ([`caps::admit`]), which hyper holds
/// the body to.
async fn read_upload(body: Incoming, kib_s: Option<u64>) -> Result<Bytes, hyper::Error> {
    let Some(rate) = kib_s.filter(|&r| r > 0) else {
        return body.collect().await.map(|c| c.to_bytes());
    };
    let bytes_per_s = rate as f64 * 1024.0;
    let start = tokio::time::Instant::now();
    let mut body = body;
    let mut buf = BytesMut::new();
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame?.into_data() {
            buf.extend_from_slice(&data);
            tokio::time::sleep_until(
                start + Duration::from_secs_f64(buf.len() as f64 / bytes_per_s),
            )
            .await;
        }
    }
    Ok(buf.freeze())
}

/// `400 IncompleteBody`: the body of an upload did not arrive whole.
fn incomplete_body(req_id: &str) -> Response<BoxBody> {
    s3_error(
        StatusCode::BAD_REQUEST,
        "IncompleteBody",
        "You did not provide the number of bytes specified by the Content-Length HTTP header.",
        req_id,
    )
}

/// The body of a request that carries no object data (a batch delete, a multipart complete, a
/// copy), read up to [`caps::MAX_CONTROL_BODY_BYTES`] whatever its framing (chunked or
/// HTTP/2 bodies have no `Content-Length` to refuse up front). `Err` is the answer: `400`, and
/// for HTTP/1.x a closed connection when the body was not read to its end.
async fn read_control(
    body: Incoming,
    version: http::Version,
    req_id: &str,
) -> Result<Bytes, Response<BoxBody>> {
    let limited = http_body_util::Limited::new(body, caps::MAX_CONTROL_BODY_BYTES as usize);
    match limited.collect().await {
        Ok(c) => Ok(c.to_bytes()),
        Err(e) if e.is::<http_body_util::LengthLimitError>() => {
            let mut resp = s3_error(
                StatusCode::BAD_REQUEST,
                "MaxMessageLengthExceeded",
                &format!(
                    "Your request was too big (the lab reads at most {} bytes of it).",
                    caps::MAX_CONTROL_BODY_BYTES
                ),
                req_id,
            );
            close_after(&mut resp, version);
            Err(resp)
        }
        Err(_) => Err(incomplete_body(req_id)),
    }
}

/// Ask an HTTP/1.x client to close the connection after `resp` (its request's body was not
/// read to its end). RFC 9113 §8.2.2 forbids connection-specific headers on HTTP/2+, where the
/// stream is reset instead.
pub(super) fn close_after(resp: &mut Response<BoxBody>, version: http::Version) {
    if version < http::Version::HTTP_2 {
        resp.headers_mut().insert(
            http::header::CONNECTION,
            http::HeaderValue::from_static("close"),
        );
    }
}

/// Read and discard a request's body up to `limit` bytes, keeping none of it (a faulted
/// request is answered once its body is in, so every client sees the answer). `false` when
/// the body went past `limit` or failed: the connection is then closed after the answer
/// (v11.1 review L1: fault paths collected any body whole).
async fn drain(mut body: Incoming, limit: u64) -> bool {
    let mut read = 0u64;
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else {
            return false;
        };
        if let Ok(data) = frame.into_data() {
            read += data.len() as u64;
            if read > limit {
                return false;
            }
        }
    }
    true
}

/// Half of `payload`, a stall, then the rest.
fn stalled_body(payload: Bytes, stall: Duration) -> BoxBody {
    let half = payload.len() / 2;
    let (first, rest) = (payload.slice(..half), payload.slice(half..));
    let stream = futures::stream::unfold(0u8, move |step| {
        let (first, rest) = (first.clone(), rest.clone());
        async move {
            match step {
                0 => Some((Ok::<_, Infallible>(Frame::data(first)), 1)),
                1 => {
                    tokio::time::sleep(stall).await;
                    Some((Ok(Frame::data(rest)), 2))
                }
                _ => None,
            }
        }
    });
    StreamBody::new(stream).boxed()
}

/// One request; a straggler is delayed after its request was read and handled, right before
/// the response goes out: the delay is time to first byte, never upload time.
pub(super) async fn serve_s3_request(
    req: Request<Incoming>,
    store: Arc<S3Store>,
) -> std::result::Result<Response<BoxBody>, std::io::Error> {
    // In flight until the response body has been sent (a sleeping straggler counts).
    let cur_inflight = store.active_inflight.fetch_add(1, Ordering::AcqRel) + 1;
    store
        .peak_inflight
        .fetch_max(cur_inflight, Ordering::Relaxed);
    let inflight_guard = ServerInflightGuard {
        store: store.clone(),
    };
    let hold = |resp: Response<BoxBody>| {
        resp.map(|inner| {
            InflightBody {
                inner,
                _guard: inflight_guard,
            }
            .boxed()
        })
    };
    let req_version = req.version();
    let upload_guard = match caps::admit(&store, req.method(), req.headers()) {
        Ok(guard) => guard,
        Err((status, code, msg)) => {
            let req_id = super::lab_request_id(
                store.req_seq.fetch_add(1, Ordering::Relaxed) + 1,
                cur_inflight,
            );
            let mut resp = s3_error(status, code, &msg, &req_id);
            // The body is not read: ask an HTTP/1.x client to close the connection (RFC 9113 §8.2.2
            // forbids connection-specific headers on HTTP/2+).
            if req_version < http::Version::HTTP_2 {
                resp.headers_mut().insert(
                    http::header::CONNECTION,
                    http::HeaderValue::from_static("close"),
                );
            }
            return Ok(hold(resp));
        }
    };
    let mut straggle = Duration::ZERO;
    let resp = handle_s3_request(req, &store, upload_guard, cur_inflight, &mut straggle).await;
    if !straggle.is_zero() {
        tokio::time::sleep(straggle).await;
    }
    resp.map(hold)
}

async fn handle_s3_request<'a>(
    req: Request<Incoming>,
    store: &'a Arc<S3Store>,
    upload_guard: Option<caps::InflightGuard<'a>>,
    cur_inflight: usize,
    straggle: &mut Duration,
) -> std::result::Result<Response<BoxBody>, std::io::Error> {
    let seq = store.req_seq.fetch_add(1, Ordering::Relaxed) + 1;
    let req_id = super::lab_request_id(seq, cur_inflight);
    let faults = store.faults.read().expect("faults lock").clone();

    let req_version = req.version();
    let method = req.method().clone();
    let uri = req.uri().clone();
    let qmap = parse_query_map(uri.query());
    // Cleanup is spared the faults and limits below, so teardown and its verification stay
    // clean: the run's cleaner (it marks its requests) and the abort of a multipart upload.
    // A workload's deletes are faulted and throttled like any request (9.3.4 spared every
    // DELETE and batch delete, so delete-heavy mixes looked clean on the fault labs).
    let is_delete_cleanup = req
        .headers()
        .contains_key(crate::engine::operator::CLEANUP_HEADER)
        || (method == Method::DELETE && qmap.contains_key("uploadId"));

    // The request faults, in the order of their table.
    let arrival = faults::Arrival {
        seq,
        inflight: cur_inflight,
        path: uri.path(),
        unmeasured: req
            .headers()
            .contains_key(crate::engine::operator::UNMEASURED_HEADER),
    };
    // How much of a faulted request's body is read before its answer: an upload's admitted
    // length ([`caps::admit`]), else a control body's.
    let drain_limit = if upload_guard.is_some() {
        store.caps.max_object_bytes
    } else {
        caps::MAX_CONTROL_BODY_BYTES
    };
    for fault in faults::REQUEST_FAULTS {
        if is_delete_cleanup && fault.spares_cleanup {
            continue;
        }
        match (fault.apply)(&faults, &store.limits, &arrival) {
            None => {}
            Some(faults::Effect::InternalError) => {
                let whole = drain(req.into_body(), drain_limit).await;
                let mut resp = internal_error(&req_id);
                if !whole {
                    close_after(&mut resp, req_version);
                }
                return Ok(resp);
            }
            Some(faults::Effect::Throttle) => {
                store.emitted_throttles.fetch_add(1, Ordering::Relaxed);
                // By default read the request body first so every client sees the 503 itself;
                // `throttle_early_close` reproduces gateways that answer and hang up mid-upload.
                let whole =
                    faults.throttle_early_close || drain(req.into_body(), drain_limit).await;
                let mut resp = throttled(&faults, req_version, &req_id);
                if !whole {
                    close_after(&mut resp, req_version);
                }
                return Ok(resp);
            }
            Some(faults::Effect::Reset) => {
                // An error from the service makes hyper drop the connection without a response.
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "lab: injected connection reset",
                ));
            }
            Some(faults::Effect::Wait(d)) => tokio::time::sleep(d).await,
            Some(faults::Effect::Queue(q)) => store.limits.serve_queued(&q).await,
            Some(faults::Effect::Straggle(d)) => *straggle = d,
        }
    }

    let trimmed_path = uri.path().trim_start_matches('/');
    if trimmed_path.is_empty() {
        return Ok(empty(StatusCode::OK, &req_id));
    }
    let (bucket, raw_key) = match trimmed_path.split_once('/') {
        Some((b, k)) => (percent_decode(b), percent_decode(k)),
        None => (percent_decode(trimmed_path), String::new()),
    };

    // Bucket-level operations (`ListObjectsV2` and batch `POST /{bucket}?delete`)
    if raw_key.is_empty() {
        if method == Method::POST && qmap.contains_key("delete") {
            return delete_objects(req, store, &bucket, &req_id).await;
        }
        if method == Method::HEAD {
            return Ok(empty(StatusCode::OK, &req_id));
        }
        if method == Method::GET && qmap.contains_key("versions") {
            return Ok(list_versions(store, &bucket, &qmap, &req_id));
        }
        if method == Method::GET {
            return Ok(list_objects(store, &faults, &bucket, &qmap, &req_id).await);
        }
    }

    // Multipart Upload APIs
    if method == Method::POST && qmap.contains_key("uploads") {
        return Ok(
            create_multipart(req.headers(), store, &faults, (&bucket, &raw_key), &req_id).await,
        );
    }
    if let Some(upload_id) = qmap.get("uploadId") {
        if method == Method::PUT {
            return upload_part(
                req,
                store,
                &faults,
                upload_guard,
                (upload_id, &qmap),
                &req_id,
            )
            .await;
        }
        if method == Method::POST {
            return complete_multipart(req, store, &faults, upload_id, &req_id).await;
        }
        if method == Method::DELETE {
            return Ok(abort_multipart(store, &faults, upload_id, &req_id).await);
        }
    }

    // Standard Single-Object CRUD
    let store_key = format!("{bucket}/{raw_key}");
    match method {
        Method::PUT => {
            let upload_kib_s = faults.upload_stream_kib_s;
            put_object(
                req,
                store,
                upload_guard,
                &bucket,
                store_key,
                &req_id,
                upload_kib_s,
            )
            .await
        }
        Method::HEAD | Method::GET => {
            let is_head = method == Method::HEAD;
            get_object(req.headers(), store, &faults, &store_key, &req_id, is_head).await
        }
        Method::DELETE => Ok(delete_object(store, &store_key, &req_id)),
        _ => Ok(empty(StatusCode::METHOD_NOT_ALLOWED, &req_id)),
    }
}

/// A response with no body.
fn empty(status: StatusCode, req_id: &str) -> Response<BoxBody> {
    Response::builder()
        .status(status)
        .header("x-amz-request-id", req_id)
        .body(full_body(Bytes::new()))
        .unwrap()
}

/// `500 InternalError`.
fn internal_error(req_id: &str) -> Response<BoxBody> {
    s3_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "InternalError",
        "We encountered an internal error. Please try again.",
        req_id,
    )
}

/// A throttled request's answer: `503 SlowDown` (or `ServiceUnavailable`), or `429
/// TooManyRequests`, with `Retry-After: 1`.
fn throttled(faults: &LabConfig, req_version: http::Version, req_id: &str) -> Response<BoxBody> {
    let status_u16 = if faults.throttle_status_code == 429 {
        429
    } else {
        503
    };
    let code_str = if status_u16 == 429 {
        "TooManyRequests"
    } else if faults.throttle_service_unavailable {
        "ServiceUnavailable"
    } else {
        "SlowDown"
    };
    let err_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <Error><Code>{code_str}</Code>\
         <Message>Please reduce your request rate.</Message>\
         <RequestId>{req_id}</RequestId></Error>"
    );
    let mut resp = Response::builder();
    if faults.throttle_early_close && req_version < http::Version::HTTP_2 {
        resp = resp.header("connection", "close");
    }
    resp.status(StatusCode::from_u16(status_u16).unwrap_or(StatusCode::SERVICE_UNAVAILABLE))
        .header("content-type", "application/xml")
        .header("retry-after", "1")
        .header("x-amz-request-id", req_id)
        .body(full_body(err_xml))
        .unwrap()
}

/// `POST /{bucket}?delete`: DeleteObjects.
async fn delete_objects(
    req: Request<Incoming>,
    store: &S3Store,
    bucket: &str,
    req_id: &str,
) -> std::result::Result<Response<BoxBody>, std::io::Error> {
    let version = req.version();
    let body_bytes = match read_control(req.into_body(), version, req_id).await {
        Ok(b) => b,
        Err(resp) => return Ok(resp),
    };
    let xml_str = String::from_utf8_lossy(&body_bytes);
    let keys = extract_xml_tag_values(&xml_str, "Key");
    let quiet = extract_xml_tag_values(&xml_str, "Quiet")
        .first()
        .is_some_and(|q| q == "true");
    let mut deleted = String::new();
    if let Ok(mut objs) = store.objects.write() {
        for k in keys {
            let full_k = format!("{bucket}/{}", k.trim_start_matches('/'));
            objs.remove(&full_k);
            if !quiet {
                deleted.push_str(&format!("<Deleted><Key>{}</Key></Deleted>", xml_escape(&k)));
            }
        }
    }
    let resp_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
                <DeleteResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{deleted}</DeleteResult>"
    );
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/xml")
        .header("x-amz-request-id", req_id)
        .body(full_body(resp_xml))
        .unwrap())
}

/// `GET /{bucket}?versions`: ListObjectVersions of an unversioned bucket.
fn list_versions(
    store: &S3Store,
    bucket: &str,
    qmap: &HashMap<String, String>,
    req_id: &str,
) -> Response<BoxBody> {
    // An unversioned bucket: every object has one version, `null`.
    let prefix = qmap.get("prefix").cloned().unwrap_or_default();
    let full = format!("{bucket}/{prefix}");
    let mut items = String::new();
    if let Ok(objs) = store.objects.read() {
        for (k, o) in objs.range(full.clone()..) {
            if !k.starts_with(&full) {
                break;
            }
            items.push_str(&format!(
                        "<Version><Key>{}</Key><VersionId>null</VersionId><IsLatest>true</IsLatest><LastModified>2026-11-19T00:00:00.000Z</LastModified><ETag>{}</ETag><Size>{}</Size><StorageClass>STANDARD</StorageClass></Version>",
                        xml_escape(&k[bucket.len() + 1..]),
                        xml_escape(&o.etag),
                        o.data.len()
                    ));
        }
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
                 <ListVersionsResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
                 <Name>{}</Name><Prefix>{}</Prefix><IsTruncated>false</IsTruncated>{items}</ListVersionsResult>",
        xml_escape(bucket),
        xml_escape(&prefix)
    );
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/xml")
        .header("x-amz-request-id", req_id)
        .body(full_body(xml))
        .unwrap()
}

/// `GET /{bucket}`: ListObjectsV2 (`list-type=2`) or ListObjects (v1), with the lab's list
/// delay.
async fn list_objects(
    store: &S3Store,
    faults: &LabConfig,
    bucket: &str,
    qmap: &HashMap<String, String>,
    req_id: &str,
) -> Response<BoxBody> {
    if !faults.list_delay.is_zero() {
        tokio::time::sleep(faults.list_delay).await;
    }
    let prefix = qmap.get("prefix").cloned().unwrap_or_default();
    let delimiter = qmap.get("delimiter").cloned().filter(|d| !d.is_empty());
    let max_keys: usize = qmap
        .get("max-keys")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000)
        .clamp(1, 1000);
    let start_after = qmap
        .get("continuation-token")
        .or_else(|| qmap.get("start-after"))
        .or_else(|| qmap.get("marker"))
        .cloned()
        .unwrap_or_default();
    let v1 = !qmap.contains_key("list-type");
    let bucket_prefix = format!("{bucket}/");
    let full_search_prefix = format!("{bucket_prefix}{prefix}");
    let mut items_xml = String::new();
    let mut common: Vec<String> = Vec::new();
    let mut count = 0_usize;
    let mut last_key = String::new();
    let mut truncated = false;

    if let Ok(objs) = store.objects.read() {
        for (full_k, obj) in objs.range(full_search_prefix.clone()..) {
            if !full_k.starts_with(&full_search_prefix) {
                break;
            }
            let rel_key = &full_k[bucket_prefix.len()..];
            if !start_after.is_empty() && rel_key <= start_after.as_str() {
                continue;
            }
            if let Some(d) = &delimiter {
                let rest = &rel_key[prefix.len()..];
                if let Some(pos) = rest.find(d.as_str()) {
                    let cp = format!("{prefix}{}", &rest[..pos + d.len()]);
                    if common.last() == Some(&cp) {
                        last_key = rel_key.to_owned();
                        continue;
                    }
                    if count >= max_keys {
                        truncated = true;
                        break;
                    }
                    common.push(cp);
                    count += 1;
                    last_key = rel_key.to_owned();
                    continue;
                }
            }
            if count >= max_keys {
                truncated = true;
                break;
            }
            count += 1;
            last_key = rel_key.to_owned();
            items_xml.push_str(&format!(
                        "<Contents><Key>{}</Key><LastModified>2026-11-19T00:00:00.000Z</LastModified><ETag>{}</ETag><Size>{}</Size><StorageClass>STANDARD</StorageClass></Contents>",
                        xml_escape(rel_key),
                        xml_escape(&obj.etag),
                        obj.data.len()
                    ));
        }
    }
    let prefixes_xml: String = common
        .iter()
        .map(|p| {
            format!(
                "<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>",
                xml_escape(p)
            )
        })
        .collect();
    let token_xml = match (truncated, v1) {
        (false, _) => String::new(),
        (true, false) => format!(
            "<NextContinuationToken>{}</NextContinuationToken>",
            xml_escape(&last_key)
        ),
        (true, true) => format!("<NextMarker>{}</NextMarker>", xml_escape(&last_key)),
    };

    let list_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
                 <ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
                 <Name>{}</Name><Prefix>{}</Prefix><KeyCount>{count}</KeyCount>\
                 <MaxKeys>{max_keys}</MaxKeys><IsTruncated>{truncated}</IsTruncated>{token_xml}{items_xml}{prefixes_xml}</ListBucketResult>",
        xml_escape(bucket),
        xml_escape(&prefix)
    );
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/xml")
        .header("x-amz-request-id", req_id)
        .body(full_body(list_xml))
        .unwrap()
}

/// `POST /{bucket}/{key}?uploads`: CreateMultipartUpload, with the lab's slow or silent
/// create.
async fn create_multipart(
    headers: &http::HeaderMap,
    store: &S3Store,
    faults: &LabConfig,
    (bucket, raw_key): (&str, &str),
    req_id: &str,
) -> Response<BoxBody> {
    let upload_id = format!(
        "mpu-{}",
        store.upload_seq.fetch_add(1, Ordering::Relaxed) + 1
    );
    if let Ok(mut ups) = store.uploads.write() {
        if ups.len() >= MAX_OPEN_UPLOADS {
            return s3_error(
                StatusCode::INSUFFICIENT_STORAGE,
                "LabTooManyUploads",
                &format!(
                    "The lab holds {MAX_OPEN_UPLOADS} open multipart uploads: complete or abort them first."
                ),
                req_id,
            );
        }
        store.multipart.created.fetch_add(1, Ordering::Relaxed);
        ups.insert(
            upload_id.clone(),
            MultipartUploadState {
                bucket: bucket.to_owned(),
                key: raw_key.to_owned(),
                parts: BTreeMap::new(),
                meta: user_meta(headers),
                content_type: header(headers, "content-type"),
            },
        );
    }
    if faults.create_never_answers {
        std::future::pending::<()>().await;
    }
    if !faults.create_delay.is_zero() {
        tokio::time::sleep(faults.create_delay).await;
    }
    let init_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <InitiateMultipartUploadResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
             <Bucket>{}</Bucket><Key>{}</Key><UploadId>{upload_id}</UploadId>\
             </InitiateMultipartUploadResult>",
        xml_escape(bucket),
        xml_escape(raw_key)
    );
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/xml")
        .header("x-amz-request-id", req_id)
        .body(full_body(init_xml))
        .unwrap()
}

/// `PUT /{bucket}/{key}?uploadId=…&partNumber=…`: UploadPart, with the lab's upload rate and
/// part faults.
async fn upload_part(
    req: Request<Incoming>,
    store: &S3Store,
    faults: &LabConfig,
    mut upload_guard: Option<caps::InflightGuard<'_>>,
    (upload_id, qmap): (&str, &HashMap<String, String>),
    req_id: &str,
) -> std::result::Result<Response<BoxBody>, std::io::Error> {
    let part_num: usize = qmap
        .get("partNumber")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    // UploadPartCopy: admitted as a copy ([`caps::admit`]), so its body is a control body and
    // nothing of it is stored. The lab does not copy parts.
    if req.headers().contains_key("x-amz-copy-source") {
        let version = req.version();
        if let Err(resp) = read_control(req.into_body(), version, req_id).await {
            return Ok(resp);
        }
        return Ok(s3_error(
            StatusCode::NOT_IMPLEMENTED,
            "NotImplemented",
            "The lab does not implement UploadPartCopy.",
            req_id,
        ));
    }
    let Ok(part_bytes) = read_upload(req.into_body(), faults.upload_stream_kib_s).await else {
        return Ok(incomplete_body(req_id));
    };
    store.multipart.parts.fetch_add(1, Ordering::Relaxed);
    store
        .multipart
        .part_bytes
        .fetch_add(part_bytes.len() as u64, Ordering::Relaxed);
    match faults.part_fault.filter(|f| part_num >= f.from_part) {
        Some(PartFault {
            kind: PartFaultKind::Deny,
            ..
        }) => {
            return Ok(s3_error(
                StatusCode::FORBIDDEN,
                "AccessDenied",
                "Access Denied (lab part fault).",
                req_id,
            ));
        }
        Some(PartFault {
            kind: PartFaultKind::Stall,
            ..
        }) => std::future::pending::<()>().await,
        None => {}
    }
    let crc = crate::util::crc32c(&part_bytes);
    let etag = format!("\"{crc:08x}\"");

    let known = match store.uploads.write() {
        Ok(mut ups) => match ups.get_mut(upload_id) {
            Some(st) => {
                st.parts.insert(part_num, part_bytes);
                true
            }
            None => false,
        },
        Err(_) => false,
    };
    if !known {
        return Ok(s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchUpload",
            "The specified upload does not exist.",
            req_id,
        ));
    }
    if let Some(g) = upload_guard.take() {
        g.commit();
    }
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("etag", etag)
        .header("x-amz-request-id", req_id)
        .body(full_body(Bytes::new()))
        .unwrap())
}

/// `POST /{bucket}/{key}?uploadId=…`: CompleteMultipartUpload (S3's minimum part size when
/// configured; a repeated complete answers as the first did).
async fn complete_multipart(
    req: Request<Incoming>,
    store: &S3Store,
    faults: &LabConfig,
    upload_id: &str,
    req_id: &str,
) -> std::result::Result<Response<BoxBody>, std::io::Error> {
    store.multipart.completed.fetch_add(1, Ordering::Relaxed);
    let version = req.version();
    if let Err(resp) = read_control(req.into_body(), version, req_id).await {
        return Ok(resp);
    }
    if !faults.multipart_merge_delay.is_zero() {
        tokio::time::sleep(faults.multipart_merge_delay).await;
    }
    enum MergeStage<'s> {
        TooSmall,
        Ready(MultipartUploadState, caps::InflightGuard<'s>),
        NotFound,
    }
    let stage = match store.uploads.write() {
        Ok(mut ups) => match ups.get(upload_id) {
            Some(st)
                if faults.min_part_size > 0
                    && st
                        .parts
                        .values()
                        .rev()
                        .skip(1)
                        .any(|p| p.len() < faults.min_part_size) =>
            {
                MergeStage::TooSmall
            }
            Some(st) => {
                let total_len: usize = st.parts.values().map(|b| b.len()).sum();
                let guard = store.usage.hold_inflight(total_len as u64);
                let st = ups.remove(upload_id).expect("checked Some");
                MergeStage::Ready(st, guard)
            }
            None => MergeStage::NotFound,
        },
        Err(_) => MergeStage::NotFound,
    };
    match stage {
        MergeStage::TooSmall => {
            // Like S3: the upload stays open (the client may abort it).
            return Ok(s3_error(
                StatusCode::BAD_REQUEST,
                "EntityTooSmall",
                "Your proposed upload is smaller than the minimum allowed object size.",
                req_id,
            ));
        }
        MergeStage::Ready(st, merge_guard) => {
            let total_len: usize = st.parts.values().map(|b| b.len()).sum();
            let mut merged = BytesMut::with_capacity(total_len);
            let num_parts = st.parts.len();
            for (_, p_bytes) in st.parts {
                merged.extend_from_slice(&p_bytes);
            }
            let frozen = merged.freeze();
            let crc = crate::util::crc32c(&frozen);
            let etag = format!("\"{crc:08x}-{num_parts}\"");

            if let Ok(mut objs) = store.objects.write() {
                let mut o = StoredObject::new(frozen, etag.clone());
                o.meta = st.meta;
                o.content_type = st.content_type;
                objs.insert(format!("{}/{}", st.bucket, st.key), o);
            }
            merge_guard.commit();
            let comp_xml = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
                         <CompleteMultipartUploadResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
                         <Location>http://localhost/{}/{}</Location>\
                         <Bucket>{}</Bucket><Key>{}</Key><ETag>{}</ETag>\
                         </CompleteMultipartUploadResult>",
                xml_escape(&st.bucket),
                xml_escape(&st.key),
                xml_escape(&st.bucket),
                xml_escape(&st.key),
                xml_escape(&etag)
            );
            if let Ok(mut done) = store.completed_uploads.write() {
                done.insert(upload_id.to_owned(), comp_xml.clone());
            }
            return Ok(Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/xml")
                .header("x-amz-request-id", req_id)
                .body(full_body(comp_xml))
                .unwrap());
        }
        MergeStage::NotFound => {}
    }
    if let Some(prev_xml) = store
        .completed_uploads
        .read()
        .ok()
        .and_then(|done| done.get(upload_id).cloned())
    {
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/xml")
            .header("x-amz-request-id", req_id)
            .body(full_body(prev_xml))
            .unwrap());
    }
    Ok(Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header("x-amz-request-id", req_id)
        .body(full_body(Bytes::new()))
        .unwrap())
}

/// `DELETE /{bucket}/{key}?uploadId=…`: AbortMultipartUpload, with the lab's slow abort.
async fn abort_multipart(
    store: &S3Store,
    faults: &LabConfig,
    upload_id: &str,
    req_id: &str,
) -> Response<BoxBody> {
    if !faults.abort_delay.is_zero() {
        tokio::time::sleep(faults.abort_delay).await;
    }
    store.multipart.aborted.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut ups) = store.uploads.write() {
        ups.remove(upload_id);
    }
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header("x-amz-request-id", req_id)
        .body(full_body(Bytes::new()))
        .unwrap()
}

/// `GET` / `HEAD /{bucket}/{key}`: GetObject and HeadObject (ranges, conditions, checksums),
/// with the lab's bandwidth caps and stalls.
async fn get_object(
    h: &http::HeaderMap,
    store: &Arc<S3Store>,
    faults: &LabConfig,
    store_key: &str,
    req_id: &str,
    is_head: bool,
) -> std::result::Result<Response<BoxBody>, std::io::Error> {
    let found = store
        .objects
        .read()
        .ok()
        .and_then(|objs| objs.get(store_key).cloned());
    let Some(obj) = found else {
        if is_head {
            return Ok(Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header("x-amz-request-id", req_id)
                .body(full_body(Bytes::new()))
                .unwrap());
        }
        return Ok(s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchKey",
            "The specified key does not exist.",
            req_id,
        ));
    };
    if let Some(m) = header(h, "if-match")
        && !etag_matches(&m, &obj.etag)
    {
        return Ok(s3_error(
            StatusCode::PRECONDITION_FAILED,
            "PreconditionFailed",
            "At least one of the pre-conditions you specified did not hold",
            req_id,
        ));
    }
    if let Some(m) = header(h, "if-none-match")
        && etag_matches(&m, &obj.etag)
    {
        return Ok(obj
            .headers(Response::builder(), false)
            .status(StatusCode::NOT_MODIFIED)
            .header("x-amz-request-id", req_id)
            .body(full_body(Bytes::new()))
            .unwrap());
    }
    let checksum =
        header(h, "x-amz-checksum-mode").is_some_and(|v| v.eq_ignore_ascii_case("enabled"));
    let total_len = obj.data.len();
    let range_hdr = header(h, "range");
    let range = match &range_hdr {
        Some(r) if total_len > 0 => match parse_http_range_header(r, total_len) {
            RangeAsk::Part(start, end) => Some((start, end)),
            RangeAsk::Whole => None,
            RangeAsk::Unsatisfiable => {
                let mut resp = s3_error(
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    "InvalidRange",
                    "The requested range is not satisfiable",
                    req_id,
                );
                resp.headers_mut().insert(
                    http::header::CONTENT_RANGE,
                    http::HeaderValue::from_str(&format!("bytes */{total_len}")).unwrap(),
                );
                return Ok(resp);
            }
        },
        _ => None,
    };
    let (status, slice, content_range) = match range {
        Some((start, end)) => (
            StatusCode::PARTIAL_CONTENT,
            obj.data.slice(start..=end),
            Some(format!("bytes {start}-{end}/{total_len}")),
        ),
        None => (StatusCode::OK, obj.data.clone(), None),
    };
    let mut b = obj
        .headers(Response::builder(), checksum && content_range.is_none())
        .status(status)
        .header("content-length", slice.len())
        .header("accept-ranges", "bytes")
        .header("x-amz-request-id", req_id);
    if let Some(cr) = content_range {
        b = b.header("content-range", cr);
    }
    let stall = faults.get_stall.filter(|g| {
        !is_head
            && g.every_n > 0
            && (store.get_seq.fetch_add(1, Ordering::Relaxed) + 1).is_multiple_of(g.every_n)
    });
    let body = if is_head {
        full_body(Bytes::new())
    } else if let Some(g) = stall {
        stalled_body(slice, g.stall)
    } else {
        build_shaped_body(
            slice,
            faults.stream_bandwidth_kib_s,
            faults.aggregate_bandwidth_kib_s.map(|k| (store.clone(), k)),
        )
        .await
    };
    Ok(b.body(body).unwrap())
}

/// `DELETE /{bucket}/{key}`: DeleteObject.
fn delete_object(store: &S3Store, store_key: &str, req_id: &str) -> Response<BoxBody> {
    if let Ok(mut objs) = store.objects.write() {
        objs.remove(store_key);
    }
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header("x-amz-request-id", req_id)
        .body(full_body(Bytes::new()))
        .unwrap()
}

fn header(h: &http::HeaderMap, name: &str) -> Option<String> {
    h.get(name).and_then(|v| v.to_str().ok()).map(str::to_owned)
}

fn user_meta(h: &http::HeaderMap) -> Vec<(String, String)> {
    h.iter()
        .filter(|(k, _)| k.as_str().starts_with("x-amz-meta-"))
        .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
        .collect()
}

/// PutObject / CopyObject, with conditional writes and checksums.
async fn put_object<'a>(
    req: Request<Incoming>,
    store: &'a S3Store,
    upload_guard: Option<caps::InflightGuard<'a>>,
    bucket: &str,
    store_key: String,
    req_id: &str,
    upload_kib_s: Option<u64>,
) -> std::result::Result<Response<BoxBody>, std::io::Error> {
    let h = req.headers().clone();
    let if_none_match = header(&h, "if-none-match");
    let if_match = header(&h, "if-match");
    let copy_source = header(&h, "x-amz-copy-source");
    let checksum = header(&h, "x-amz-checksum-crc32c");
    let version = req.version();
    // A copy carries no object data: its body (if any) is read like a control body, never
    // kept (v11.1 review L1: it was read whole, outside the store's accounting).
    let body_bytes = if copy_source.is_some() {
        match read_control(req.into_body(), version, req_id).await {
            Ok(_) => Bytes::new(),
            Err(resp) => return Ok(resp),
        }
    } else {
        match read_upload(req.into_body(), upload_kib_s).await {
            Ok(b) => b,
            Err(_) => return Ok(incomplete_body(req_id)),
        }
    };
    let fail = |status, code: &str, msg: &str| Ok(s3_error(status, code, msg, req_id));

    // Reserve store quota for CopyObject BEFORE taking `objects.write()` so a scan never deadlocks.
    let copy_reservation = if let Some(raw_src) = &copy_source {
        let src = percent_decode(raw_src.split('?').next().unwrap_or_default());
        let src = src.trim_start_matches('/').to_owned();
        let src_len = store
            .objects
            .read()
            .map_err(|_| std::io::Error::other("lab store poisoned"))?
            .get(&src)
            .map(|o| o.data.len() as u64);
        let Some(src_len) = src_len else {
            return fail(
                StatusCode::NOT_FOUND,
                "NoSuchKey",
                "The specified key does not exist.",
            );
        };
        if src_len > store.caps.max_object_bytes {
            return fail(
                StatusCode::BAD_REQUEST,
                "EntityTooLarge",
                &format!(
                    "Your proposed upload exceeds the maximum allowed size ({} bytes).",
                    store.caps.max_object_bytes
                ),
            );
        }
        match store
            .usage
            .try_reserve(store, src_len, store.caps.max_store_bytes)
        {
            Ok(g) => Some((src, src_len, g)),
            Err(held) => {
                return fail(
                    StatusCode::INSUFFICIENT_STORAGE,
                    "LabStoreFull",
                    &format!(
                        "The lab store is full ({held} bytes held, limit {} bytes): delete objects or restart it with a larger --max-store-size.",
                        store.caps.max_store_bytes
                    ),
                );
            }
        }
    } else {
        None
    };

    let mut objs = store
        .objects
        .write()
        .map_err(|_| std::io::Error::other("lab store poisoned"))?;
    // Preconditions are checked and the object replaced under one lock: concurrent conditional
    // writers see exactly one winner, like S3.
    let existing = objs.get(&store_key);
    if if_none_match.as_deref().is_some_and(|v| v.trim() == "*") && existing.is_some() {
        return fail(
            StatusCode::PRECONDITION_FAILED,
            "PreconditionFailed",
            "At least one of the pre-conditions you specified did not hold",
        );
    }
    if let Some(m) = &if_match {
        match existing {
            None => {
                return fail(
                    StatusCode::NOT_FOUND,
                    "NoSuchKey",
                    "The specified key does not exist.",
                );
            }
            Some(o) if !etag_matches(m, &o.etag) => {
                return fail(
                    StatusCode::PRECONDITION_FAILED,
                    "PreconditionFailed",
                    "At least one of the pre-conditions you specified did not hold",
                );
            }
            Some(_) => {}
        }
    }

    if let Some((src, reserved_len, copy_guard)) = copy_reservation {
        let Some(mut o) = objs.get(&src).cloned() else {
            return fail(
                StatusCode::NOT_FOUND,
                "NoSuchKey",
                "The specified key does not exist.",
            );
        };
        if o.data.len() as u64 > reserved_len {
            // Source was concurrently replaced by a larger object; enforce cap strictly.
            return fail(
                StatusCode::CONFLICT,
                "OperationAborted",
                "The source object changed during copy; please retry.",
            );
        }
        if header(&h, "x-amz-metadata-directive").is_some_and(|d| d.eq_ignore_ascii_case("REPLACE"))
        {
            o.meta = user_meta(&h);
            o.content_type = header(&h, "content-type");
        }
        o.last_modified = std::time::SystemTime::now();
        let etag = o.etag.clone();
        objs.insert(store_key, o);
        drop(objs);
        copy_guard.commit();
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <CopyObjectResult><LastModified>{}</LastModified><ETag>{}</ETag></CopyObjectResult>",
            crate::util::now_rfc3339(),
            xml_escape(&etag)
        );
        let _ = bucket;
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/xml")
            .header("x-amz-request-id", req_id)
            .body(full_body(xml))
            .unwrap());
    }

    if let Some(c) = &checksum
        && *c != crc32c_b64(&body_bytes)
    {
        return fail(
            StatusCode::BAD_REQUEST,
            "BadDigest",
            "The CRC32C you specified did not match the calculated checksum.",
        );
    }
    let crc = crate::util::crc32c(&body_bytes);
    let etag = format!("\"{crc:08x}\"");
    let mut o = StoredObject::new(body_bytes, etag.clone());
    o.meta = user_meta(&h);
    o.content_type = header(&h, "content-type");
    o.checksum_crc32c = checksum.clone();
    objs.insert(store_key, o);
    drop(objs);
    if let Some(g) = upload_guard {
        g.commit();
    }
    let mut b = Response::builder()
        .status(StatusCode::OK)
        .header("etag", etag)
        .header("x-amz-request-id", req_id);
    if let Some(c) = checksum {
        b = b.header("x-amz-checksum-crc32c", c);
    }
    Ok(b.body(full_body(Bytes::new())).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A malformed or reversed range is ignored (the whole object); one past the end, or an
    /// empty suffix, is unsatisfiable.
    #[test]
    fn ranges_parse_as_rfc_9110_and_s3_read_them() {
        let p = |h: &str| parse_http_range_header(h, 10);
        assert_eq!(p("bytes=2-4"), RangeAsk::Part(2, 4));
        assert_eq!(p("bytes=2-"), RangeAsk::Part(2, 9));
        assert_eq!(p("bytes=8-100"), RangeAsk::Part(8, 9));
        assert_eq!(p("bytes=-3"), RangeAsk::Part(7, 9));
        assert_eq!(p("bytes=-30"), RangeAsk::Part(0, 9));
        for whole in [
            "bytes=5-2",
            "bytes=x-3",
            "items=0-3",
            "bytes=3",
            "bytes=-",
            "bytes=1-y",
        ] {
            assert_eq!(p(whole), RangeAsk::Whole, "{whole}");
        }
        assert_eq!(p("bytes=10-"), RangeAsk::Unsatisfiable);
        assert_eq!(p("bytes=10-12"), RangeAsk::Unsatisfiable);
        assert_eq!(p("bytes=-0"), RangeAsk::Unsatisfiable);
    }

    /// A shaped body paces against its start: 2 MiB at 8 MiB/s in 32 KiB chunks takes about
    /// 250 ms. Sleeping each chunk's time after the chunk added every timer overshoot (64 of
    /// them) and drifted below the cap. On tokio's paused clock, whose timers overshoot to the
    /// next millisecond and no further: on the real one, a macOS runner that woke the last chunk
    /// 31 ms late read as drift.
    #[tokio::test(start_paused = true)]
    async fn a_shaped_body_keeps_its_rate() {
        let payload = Bytes::from(vec![7u8; 2 << 20]);
        let start = tokio::time::Instant::now();
        let body = build_shaped_body(payload, Some(8 << 10), None).await;
        let got = body.collect().await.unwrap().to_bytes();
        let took = start.elapsed();
        assert_eq!(got.len(), 2 << 20);
        // The last chunk is due at (2 MiB - 32 KiB) / 8 MiB/s.
        let due = Duration::from_secs_f64(((2 << 20) - (32 << 10)) as f64 / (8 << 20) as f64);
        assert!(took >= due, "{took:?}");
        assert!(
            took <= due + Duration::from_millis(1),
            "{took:?} for {due:?}"
        );
    }

    /// v11.1 review: multipart uploads created and never completed hold no bytes, so the store's
    /// byte cap did not bound them.
    #[tokio::test]
    async fn open_multipart_uploads_are_bounded() {
        let store = S3Store::new(LabConfig::default(), LabLimits::default());
        let faults = LabConfig::default();
        let h = http::HeaderMap::new();
        for i in 0..MAX_OPEN_UPLOADS {
            let r = create_multipart(&h, &store, &faults, ("b", &format!("k{i}")), "r").await;
            assert_eq!(r.status(), StatusCode::OK);
        }
        let r = create_multipart(&h, &store, &faults, ("b", "one-more"), "r").await;
        assert_eq!(r.status(), StatusCode::INSUFFICIENT_STORAGE);
        assert_eq!(store.uploads.read().unwrap().len(), MAX_OPEN_UPLOADS);
    }

    #[test]
    fn batch_delete_xml_preserves_plus_percent_and_entities() {
        let keys = [
            "dir/a+b.parquet",
            "dir/a%2Bb.parquet",
            "dir/x&y<z>\"'.bin",
            "dir/nested&amp;lt;.bin",
        ];
        let body: String = keys
            .iter()
            .map(|k| format!("<Object><Key>{}</Key></Object>", xml_escape(k)))
            .collect();
        let xml = format!("<Delete>{body}</Delete>");
        let parsed = extract_xml_tag_values(&xml, "Key");
        assert_eq!(parsed, keys);
    }
}
