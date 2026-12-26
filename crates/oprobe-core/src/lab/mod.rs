//! `oprobe lab`: a local S3-compatible server (HTTP/1.1, HTTP/2, TLS 1.3) with programmable
//! faults — added latency, stragglers, bandwidth caps, slow multipart completion and real
//! `429`/`503 SlowDown` throttling — for reproducing storage problems without a cloud account.
//!
//! Supports PutObject (incl. user metadata, content type, CRC32C checksums and conditional
//! `If-None-Match: *` / `If-Match` writes), CopyObject, GetObject (incl. `Range`, suffix and
//! open-ended ranges, `416` when unsatisfiable, conditional reads), HeadObject, DeleteObject,
//! DeleteObjects, ListObjectsV2 / ListObjects (prefix, delimiter, `max-keys` pagination with
//! continuation tokens / markers), presigned GETs (signatures are not checked) and the
//! multipart upload API (with S3's minimum part size when configured). Not supported:
//! versioning, redirects, ACLs, SSE.
//!
//! Faults: added latency, stragglers, bandwidth caps, slow multipart completion, `429`/`503`
//! throttling (periodic or above a concurrency), `500` errors and connection resets.
//!
//! [`Scenario`] names fault presets; `lab://NAME` targets start one in-process.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Result;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as AutoServerBuilder;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

pub(crate) mod faults;

pub(crate) use faults::{KeyRateLimitFault, QueueFault, RateLimitFault};

use crate::config::{DatasetSpec, Preset, Profile};

pub(crate) mod caps;
pub(crate) use caps::LabLimits;
mod s3;
mod tls;

use s3::{S3Store, serve_s3_request};

struct LabTls {
    ca_pem: String,
    cert_pem: String,
    key_pem: String,
}

/// A CA and a `localhost` server certificate generated once per process: valid from yesterday for
/// 30 days, ECDSA P-256, SANs `localhost` / `127.0.0.1` / `::1`, server-auth EKU — what strict
/// verifiers (macOS Security.framework, the platform verifier reqwest uses) accept.
fn lab_tls() -> &'static LabTls {
    static TLS: std::sync::OnceLock<LabTls> = std::sync::OnceLock::new();
    TLS.get_or_init(|| generate_lab_tls().expect("generate lab certificates"))
}

fn generate_lab_tls() -> std::result::Result<LabTls, rcgen::Error> {
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, KeyUsagePurpose, date_time_ymd,
    };
    let today = crate::util::utc_today();
    let (y0, m0, d0) = crate::util::civil_from_days(today - 1);
    let (y1, m1, d1) = crate::util::civil_from_days(today + 30);
    let validity = |p: &mut CertificateParams| {
        p.not_before = date_time_ymd(y0 as i32, m0 as u8, d0 as u8);
        p.not_after = date_time_ymd(y1 as i32, m1 as u8, d1 as u8);
    };

    let ca_key = KeyPair::generate()?;
    let mut ca = CertificateParams::new(Vec::<String>::new())?;
    ca.distinguished_name
        .push(DnType::CommonName, "oprobe lab CA (generated)");
    ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    validity(&mut ca);
    let ca_cert = ca.self_signed(&ca_key)?;

    let key = KeyPair::generate()?;
    let mut leaf = CertificateParams::new(vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ])?;
    leaf.distinguished_name
        .push(DnType::CommonName, "localhost");
    leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    validity(&mut leaf);
    let issuer = Issuer::from_params(&ca, &ca_key);
    let cert = leaf.signed_by(&key, &issuer)?;
    Ok(LabTls {
        ca_pem: ca_cert.pem(),
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    })
}

/// PEM of the CA that signs the lab's TLS certificate in this process (trust it as `ca_cert`).
pub fn lab_ca_pem() -> &'static str {
    &lab_tls().ca_pem
}

/// The protocol a lab server speaks (`lab://NAME?proto=…`, design v5 §3, M6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum LabProto {
    /// Plain HTTP/1.1 and HTTP/2 with prior knowledge (h2c), detected per connection (the
    /// default: `http.version` `h1` and `h2` both work).
    #[default]
    H2c,
    /// Plain HTTP/1.1 only.
    H1,
    /// TLS 1.3 with ALPN offering `h2` and `http/1.1`.
    Https,
    /// TLS 1.3 with ALPN preferring `h2` (`http/1.1` stays offered: oprobe's own setup
    /// traffic — preflight, dataset, cleanup — uses OpenDAL's default HTTP/1.1 client).
    /// `LabConfig::h2_only` makes a server that refuses every other protocol.
    H2,
}

impl LabProto {
    pub(crate) const ALL: [LabProto; 4] =
        [LabProto::H2c, LabProto::H1, LabProto::Https, LabProto::H2];

    pub(crate) fn name(self) -> &'static str {
        match self {
            LabProto::H2c => "h2c",
            LabProto::H1 => "h1",
            LabProto::Https => "https",
            LabProto::H2 => "h2",
        }
    }

    pub(crate) fn parse(s: &str) -> std::result::Result<Self, crate::errors::OprobeError> {
        let l = s.trim().to_ascii_lowercase();
        LabProto::ALL
            .into_iter()
            .find(|p| p.name() == l)
            .ok_or_else(|| {
                crate::input::invalid(format!("unknown lab protocol `{}`", s.trim()))
                    .with_hint("use proto=h1, h2c (plain), https or h2 (TLS with ALPN)")
            })
    }

    pub(crate) fn tls(self) -> bool {
        matches!(self, LabProto::Https | LabProto::H2)
    }

    /// The server settings of this protocol.
    pub(crate) fn apply(self, c: &mut LabConfig) {
        c.enable_tls = self.tls();
        // `Connection: close` is HTTP/1.1's: over h2 the close would not happen.
        c.enable_http2 = !matches!(self, LabProto::H1) && !c.close_connections;
    }
}

/// Fault profile for the lab server.
#[derive(Clone, Debug, Default)]
pub struct LabConfig {
    pub enable_tls: bool,
    pub enable_http2: bool,
    /// With TLS: offer only `h2` in ALPN (clients that cannot speak HTTP/2 fail the handshake).
    pub h2_only: bool,
    pub base_ttfb_delay: Duration,
    /// Each request waits up to this long more, at random: a service's latency varies.
    pub ttfb_spread: Duration,
    pub multipart_merge_delay: Duration,
    pub straggler_every_n: usize,
    pub straggler_delay: Duration,
    pub max_inflight_before_503: Option<usize>,
    pub throttle_every_n_requests: Option<usize>,
    pub throttle_status_code: u16,
    /// Answer a throttled 503 with `ServiceUnavailable` ("reduce your request rate", as S3
    /// also does) instead of `SlowDown`.
    pub throttle_service_unavailable: bool,
    pub stream_bandwidth_kib_s: Option<u64>,
    /// Answer throttled requests immediately and close the connection without reading the
    /// request body, as real gateways do. Clients then often see a reset or abort while still
    /// uploading instead of the 503 (always on Windows), and must retry the upload.
    pub throttle_early_close: bool,
    /// Answer every n-th request with `500 InternalError`.
    pub error_every_n: Option<usize>,
    /// Drop the connection (no response) on every n-th request.
    pub reset_every_n: Option<usize>,
    /// Reject multipart uploads whose parts (except the last) are smaller than this, like S3
    /// (`EntityTooSmall`, 5 MiB). 0 = any size.
    pub min_part_size: usize,
    /// A token bucket over every request (a rate limit; optionally time-varying).
    pub rate_limit: Option<RateLimitFault>,
    /// One token bucket per key or prefix (a hot key throttles, the others are served).
    pub key_rate_limit: Option<KeyRateLimitFault>,
    /// An M/M/c queue in front of the handler (latency grows with the requests in flight).
    pub queue: Option<QueueFault>,
    /// Cap the bandwidth of all response bodies together (KiB/s, shared by every stream).
    pub aggregate_bandwidth_kib_s: Option<u64>,
    /// Answer this share of requests with a random `503 SlowDown` (half) or `500` (half),
    /// unrelated to the load.
    pub server_error_ratio: Option<f64>,
    /// Fail the parts of multipart uploads from a part number on (a write that breaks
    /// mid-way).
    pub part_fault: Option<PartFault>,
    /// Create multipart uploads but never answer `CreateMultipartUpload`: the client does not
    /// learn the upload id, so it can neither use the upload nor abort it.
    pub create_never_answers: bool,
    /// Create multipart uploads at once but answer `CreateMultipartUpload` only after this
    /// long (a slow create: a client that gives up on it first does not learn the upload id).
    pub create_delay: Duration,
    /// Carry out and answer `AbortMultipartUpload` only after this long (a slow abort: a
    /// client that gives up on it first leaves the upload).
    pub abort_delay: Duration,
    /// Every n-th object GET sends half its body, then stalls (a hung connection mid-body: only
    /// an I/O timeout ends it early).
    pub get_stall: Option<GetStall>,
    /// Read each upload body (`PutObject`, `UploadPart`) at most this fast (KiB/s, per
    /// stream): the client's send backs up behind it, as on a link that limits each
    /// connection.
    pub upload_stream_kib_s: Option<u64>,
    /// Every new connection waits this long before the server starts it (TLS: before the
    /// handshake, so the client counts it as connection setup): a handshake across a WAN.
    pub handshake_delay: Duration,
    /// Close every connection after one response (`Connection: close`, HTTP/1.1 only): a
    /// service or a proxy in front of it that does not keep connections alive.
    pub close_connections: bool,
    /// Every `ListObjects` page waits this long more than other requests (a listing walks the
    /// service's index).
    pub list_delay: Duration,
}

/// A stalled GET: every `every_n`-th object GET (HEADs excluded) stops halfway through its body
/// for `stall`, then finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GetStall {
    pub every_n: u64,
    pub stall: Duration,
}

/// A fault on `UploadPart` requests: parts numbered `from_part` and above (1-based, as S3
/// numbers them) are received and then fail as `kind` says; earlier parts are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartFault {
    pub from_part: usize,
    pub kind: PartFaultKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartFaultKind {
    /// `403 AccessDenied`: a persistent error no client retries.
    Deny,
    /// No answer, ever: only a client timeout or a cancellation ends the request.
    Stall,
}

/// What the lab saw of multipart uploads (server-side counts, whatever the client reports).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MultipartCounts {
    /// `CreateMultipartUpload` requests.
    pub created: u64,
    /// `UploadPart` requests whose body arrived (failed and stalled ones included).
    pub parts: u64,
    /// Bytes of those parts.
    pub part_bytes: u64,
    /// `CompleteMultipartUpload` requests.
    pub completed: u64,
    /// `AbortMultipartUpload` requests.
    pub aborted: u64,
}

#[derive(Default)]
struct MultipartCounters {
    created: AtomicU64,
    parts: AtomicU64,
    part_bytes: AtomicU64,
    completed: AtomicU64,
    aborted: AtomicU64,
}

/// Ask Windows for 1 ms timer resolution while a lab runs in this process (once; it lasts for
/// the process). An idle Tokio runtime otherwise parks with the default 15.6 ms resolution while
/// a busy one fires timers promptly, so the lab's delays — and with them its capacity — would
/// depend on how many workers keep the runtime busy (an M/M/4 queue then seemed to gain goodput
/// from more workers). Elsewhere a no-op.
fn fine_timers() {
    #[cfg(windows)]
    {
        #[link(name = "winmm")]
        unsafe extern "system" {
            fn timeBeginPeriod(period_ms: u32) -> u32;
        }
        static ONCE: std::sync::Once = std::sync::Once::new();
        // SAFETY: `timeBeginPeriod` takes a plain integer and has no memory-safety
        // preconditions; a failure (TIMERR_NOCANDO) leaves the default resolution.
        ONCE.call_once(|| unsafe {
            timeBeginPeriod(1);
        });
    }
}

/// Named fault presets for `lab://NAME` targets, `oprobe lab --scenario` and `oprobe demo`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Scenario {
    /// No faults (S3 semantics only).
    #[default]
    Clean,
    /// Modest latency, throttling above a concurrency and ~2.5% TTFB stragglers.
    Demo,
    /// `503 SlowDown` above 8 concurrent requests.
    Throttle,
    /// ~3% of requests wait 400 ms before answering.
    Stragglers,
    /// 20 ms latency and a 4 MiB/s cap per response stream.
    Lossy,
    /// 4% `500 InternalError` and 2% connection resets.
    Flaky,
    /// The demo's limit without stragglers, for the parquet preset (HEAD, footer, then 4
    /// parallel column reads): 503 above 24 in flight, so the default 6 parquet workers fit
    /// (6 × 4 = 24) and 12 throttle.
    Parquet,
    /// A token bucket: 100 requests/s (burst 30), whatever the concurrency.
    RateLimit,
    /// One token bucket per key (40 requests/s): zipf reads make the hottest keys throttle.
    HotKey,
    /// An aggregate bandwidth cap: 16 MiB/s shared by every response stream.
    Bandwidth,
    /// An M/M/4 queue (10 ms mean service): latency grows with the requests in flight.
    Queueing,
    /// A rate limit that drops from 600 to 150 requests/s 1.5 s after the first measured
    /// request: half way through the default 3 s window (the upload and the warmup do not
    /// count, see `faults::LimitState::elapsed`).
    TimeVarying,
    /// 5% random 5xx unrelated to the load (half 503 SlowDown, half 500 InternalError).
    Noisy,
    /// One object GET in 50 stalls 2.5 s halfway through its body (20 ms latency: 16 workers
    /// leave the client idle, so a hung worker is goodput lost). Not 1 in 100: the stalls were
    /// then the p99 itself, and whether a cut-and-retried GET (≈90 ms) or a fast one sat at the
    /// p99 was a coin toss that read as a p99 cost of the timeout about one prove in five.
    Hang,
    /// Every upload stream is read at 32 MiB/s (a link that limits each connection): parts sent
    /// one after another add up.
    Uplink,
    /// Every new connection costs a 20 ms handshake (TLS across a WAN), 5 ms latency.
    Dial,
    /// As `Dial`, and every connection closes after one response (`Connection: close`).
    Churn,
    /// Every list page costs 25 ms more than a GET; the default workload lists partitions.
    Listing,
}

impl Scenario {
    pub(crate) const ALL: [Scenario; 18] = [
        Scenario::Clean,
        Scenario::Demo,
        Scenario::Throttle,
        Scenario::Stragglers,
        Scenario::Lossy,
        Scenario::Flaky,
        Scenario::Parquet,
        Scenario::RateLimit,
        Scenario::HotKey,
        Scenario::Bandwidth,
        Scenario::Queueing,
        Scenario::TimeVarying,
        Scenario::Noisy,
        Scenario::Hang,
        Scenario::Uplink,
        Scenario::Dial,
        Scenario::Churn,
        Scenario::Listing,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Scenario::Clean => "clean",
            Scenario::Demo => "demo",
            Scenario::Throttle => "throttle",
            Scenario::Stragglers => "stragglers",
            Scenario::Lossy => "lossy",
            Scenario::Flaky => "flaky",
            Scenario::Parquet => "parquet",
            Scenario::RateLimit => "ratelimit",
            Scenario::HotKey => "hotkey",
            Scenario::Bandwidth => "bandwidth",
            Scenario::Queueing => "queueing",
            Scenario::TimeVarying => "timevarying",
            Scenario::Noisy => "noisy",
            Scenario::Hang => "hang",
            Scenario::Uplink => "uplink",
            Scenario::Dial => "dial",
            Scenario::Churn => "churn",
            Scenario::Listing => "listing",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Scenario::Clean => "no faults: S3 semantics only",
            Scenario::Demo => {
                "8 ms latency, 2.5% stragglers (+250 ms), 503 SlowDown above 40 concurrent requests; \
                 default workload: small-files, 64 × 64 KiB, 16 workers, 0.5 s warmup, 8 s"
            }
            Scenario::Throttle => {
                "5 ms latency, 503 SlowDown above 8 concurrent requests; default workload: small-files, 64 workers"
            }
            Scenario::Stragglers => "5 ms latency, 3% of requests wait 400 ms",
            Scenario::Lossy => {
                "20 ms latency, responses capped at 4 MiB/s per stream; \
                 default workload: whole reads of 8 × 4 MiB, 4 workers, 2 s"
            }
            Scenario::Flaky => "5 ms latency, 4% 500 InternalError, 2% connection resets",
            Scenario::Parquet => {
                "8 ms latency, 503 SlowDown above 24 concurrent requests, no stragglers; \
                 default workload: the parquet preset, 6 workers"
            }
            Scenario::RateLimit => {
                "12 ms latency, 503 SlowDown above 100 requests/s (token bucket, burst 30); \
                 default workload: whole-object reads of 64 × 16 KiB, 16 workers"
            }
            Scenario::HotKey => {
                "5 ms latency, 503 SlowDown above 40 requests/s per key; \
                 default workload: zipf(1.2) reads of 64 × 16 KiB, 16 workers"
            }
            Scenario::Bandwidth => {
                "5 to 50 ms latency, all response bodies share 16 MiB/s; \
                 default workload: reads of 32 × 512 KiB, 8 workers"
            }
            Scenario::Queueing => {
                "M/M/4 queue, 10 ms mean service time (latency grows with the requests in flight); \
                 default workload: reads of 64 × 16 KiB, 16 workers"
            }
            Scenario::TimeVarying => {
                "5 ms latency, 503 SlowDown above 600 requests/s, dropping to 150 requests/s \
                 1.5 s into the measured window; default workload: reads of 64 × 16 KiB, 16 workers"
            }
            Scenario::Noisy => {
                "5 ms latency, 5% random 5xx (half 503 SlowDown, half 500) unrelated to the load; \
                 default workload: reads of 64 × 16 KiB, 8 workers"
            }
            Scenario::Hang => {
                "20 ms latency, one object GET in 50 stalls 2.5 s halfway through its body; \
                 default workload: reads of 64 × 64 KiB, 16 workers"
            }
            Scenario::Uplink => {
                "5 ms latency, every upload stream is read at 32 MiB/s; \
                 default workload: the large-objects preset, 4 workers"
            }
            Scenario::Dial => {
                "5 ms latency, every new connection waits 20 ms before its handshake; \
                 default workload: reads of 64 × 16 KiB, 4 workers, http.keep_alive = false"
            }
            Scenario::Churn => {
                "5 ms latency, every new connection waits 20 ms before its handshake, and every \
                 connection closes after one response (HTTP/1.1 only); \
                 default workload: reads of 64 × 16 KiB, 4 workers"
            }
            Scenario::Listing => {
                "5 ms latency, every list page 25 ms more; \
                 default workload: listings of 4 partitions of 128 keys, 4 workers, list.limit = 16"
            }
        }
    }

    /// Typed: see [`crate::input::lab_scenario`].
    pub(crate) fn parse(s: &str) -> Result<Self> {
        Ok(crate::input::lab_scenario(s)?)
    }

    /// The server configuration of this scenario (plain HTTP/1.1 + h2c, S3 part-size rules).
    pub fn config(self) -> LabConfig {
        let ms = Duration::from_millis;
        let base = LabConfig {
            enable_http2: true,
            throttle_status_code: 503,
            min_part_size: 5 * 1024 * 1024,
            ..Default::default()
        };
        match self {
            Scenario::Clean => base,
            Scenario::Demo => LabConfig {
                base_ttfb_delay: ms(8),
                max_inflight_before_503: Some(DEMO_THROTTLE_ABOVE),
                straggler_every_n: DEMO_STRAGGLER_EVERY,
                straggler_delay: ms(DEMO_STRAGGLER_MS),
                ..base
            },
            Scenario::Throttle => LabConfig {
                base_ttfb_delay: ms(5),
                max_inflight_before_503: Some(8),
                ..base
            },
            Scenario::Stragglers => LabConfig {
                base_ttfb_delay: ms(5),
                straggler_every_n: 33,
                straggler_delay: ms(400),
                ..base
            },
            Scenario::Lossy => LabConfig {
                base_ttfb_delay: ms(20),
                stream_bandwidth_kib_s: Some(4096),
                ..base
            },
            Scenario::Flaky => LabConfig {
                base_ttfb_delay: ms(5),
                error_every_n: Some(25),
                reset_every_n: Some(50),
                ..base
            },
            Scenario::Parquet => LabConfig {
                base_ttfb_delay: ms(8),
                max_inflight_before_503: Some(24),
                ..base
            },
            Scenario::RateLimit => LabConfig {
                base_ttfb_delay: ms(RATELIMIT_LATENCY_MS),
                rate_limit: Some(RateLimitFault {
                    requests_per_s: RATELIMIT_REQUESTS_PER_S,
                    burst: RATELIMIT_BURST,
                    after: None,
                }),
                ..base
            },
            Scenario::HotKey => LabConfig {
                base_ttfb_delay: ms(5),
                key_rate_limit: Some(KeyRateLimitFault {
                    requests_per_s: 40.0,
                    burst: 4,
                    by_prefix: false,
                }),
                ..base
            },
            // With one latency, streams that a pause of the client set in step stayed in step,
            // and a cap that streams share shows only when their number varies.
            Scenario::Bandwidth => LabConfig {
                base_ttfb_delay: ms(5),
                ttfb_spread: ms(45),
                aggregate_bandwidth_kib_s: Some(16 * 1024),
                ..base
            },
            Scenario::Queueing => LabConfig {
                queue: Some(QueueFault {
                    servers: 4,
                    service: ms(10),
                }),
                ..base
            },
            Scenario::TimeVarying => LabConfig {
                base_ttfb_delay: ms(5),
                rate_limit: Some(RateLimitFault {
                    requests_per_s: 600.0,
                    burst: 20,
                    // Half the default window (from its first request).
                    after: Some((ms(1500), 150.0)),
                }),
                ..base
            },
            Scenario::Noisy => LabConfig {
                base_ttfb_delay: ms(5),
                server_error_ratio: Some(0.05),
                ..base
            },
            Scenario::Hang => LabConfig {
                base_ttfb_delay: ms(20),
                get_stall: Some(GetStall {
                    every_n: 50,
                    stall: ms(2500),
                }),
                ..base
            },
            Scenario::Uplink => LabConfig {
                base_ttfb_delay: ms(5),
                upload_stream_kib_s: Some(UPLINK_STREAM_KIB_S),
                ..base
            },
            Scenario::Dial => LabConfig {
                base_ttfb_delay: ms(5),
                handshake_delay: ms(20),
                ..base
            },
            Scenario::Churn => LabConfig {
                base_ttfb_delay: ms(5),
                handshake_delay: ms(20),
                close_connections: true,
                enable_http2: false,
                ..base
            },
            Scenario::Listing => LabConfig {
                base_ttfb_delay: ms(5),
                list_delay: ms(25),
                ..base
            },
        }
    }
}

/// The per-stream upload rate of `lab://uplink` (KiB/s).
pub const UPLINK_STREAM_KIB_S: u64 = 32 * 1024;

/// Requests in flight above which `lab://demo` answers `503 SlowDown`. Above its workers with
/// room for the stragglers' re-issues: the server still counts a request the client cut until it
/// answers, so the top finding's remedy (TailCutLayer) proves without throttling (design 7 A2:
/// a candidate over `--max-throttle` is not a proof).
pub const DEMO_THROTTLE_ABOVE: usize = 40;
/// Workers of the `lab://demo` default workload: below the lab's in-flight limit, so the profile
/// is about its stragglers, and the top finding proves on goodput.
///
/// 16, well inside the limit on any machine. With the remedy (TailCutLayer) a cut straggler
/// stays in flight at the lab until it answers, up to [`DEMO_STRAGGLER_MS`] later, while its
/// worker sends the next request. `w` workers send at most `w / 8 ms` requests a second
/// (the lab's latency is the floor, whatever the machine), one in
/// [`DEMO_STRAGGLER_EVERY`] is a straggler, so at most `w / 0.008 / 40 × 0.25 = 0.78 w` cut
/// requests linger: 16 + 12.5 = 28.5 in flight at the very most, against a limit of 40. 9.2
/// ran 28 workers (28 + 21.9 = 49.9 at the bound): the proof stayed under the limit only
/// while the machine was slow enough — it measured 37 in flight at 2 000 operations/s — and
/// a faster one made the candidate throttle, which `--max-throttle` rightly refuses.
pub(crate) const DEMO_CONCURRENCY: usize = 16;
/// Every Nth request of `lab://demo` is a straggler.
pub(crate) const DEMO_STRAGGLER_EVERY: usize = 40;
/// Extra delay of a `lab://demo` straggler.
pub(crate) const DEMO_STRAGGLER_MS: u64 = 250;
/// Workers of the `lab://throttle` default workload: six times its in-flight limit of 8. At
/// the profile default of 16, a few tenths of a percent of the operations met a 503 and its 1 s
/// backoff, above the p99: the finding's remedy (a cap at the limit) then only queued the
/// workers, and its prove on p99 could not decide (W8).
///
/// More than 32: the workers start in step, so each burst rejects `workers − 8` of them, and
/// those are the slow operations of a trial. The lab serves at most 8 requests per 5 ms
/// (1 600/s), so a 2 s trial holds up to 3 200 operations and its p99 is the backoff only
/// when more than 32 are slow. With 32 workers a burst rejects 24: about 1 % of a trial, on
/// either side of the p99 depending on how fast the machine is (on a fast CI runner the
/// baseline read 9 ms in some trials and 1 s in others, and the prove could not decide).
/// With 48 a burst rejects 40: 1.25 % of the most a 2 s trial can hold, still near the p99.
/// With 64 it rejects 56, 1.75 % of those 3 200 and more of any trial a real machine
/// completes, so the baseline's p99 is the backoff whatever the machine's speed.
pub(crate) const THROTTLE_CONCURRENCY: usize = 64;

/// `lab://ratelimit`: latency, rate and burst of its token bucket.
///
/// The remedy of a rate limit is a cap on the requests in flight, and `k` in flight send
/// `k / (latency + overhead)` requests a second, so the numbers decide which cap fits. They
/// are chosen so that the answer is the same on every machine, for a client overhead per
/// request anywhere from 0.15 ms to 3 ms:
/// - a cap of 1 sends 67 to 82 requests/s, at most 82 % of the rate: never throttled;
/// - a cap of 2 sends 133 to 164 requests/s, at least a third over the rate: it drains the
///   burst within a second and is throttled in every sizing trial.
///
/// 9.2 had 5 ms and 300 requests/s (burst 20): a cap of 2 sent 250 to 390 requests/s, on
/// either side of the rate with the machine. On a fast CI runner (310 requests/s) a short
/// sizing trial stayed inside the burst, the cap was sized at 2, and the proof came out
/// `worse`.
///
/// The burst is larger than what a small in-flight cap serves in eight service times
/// (2 × 8 = 16): after each lull the bucket serves a burst no such cap carries, which is what
/// tells this lab from an in-flight limit when the workers sleep a second and wake in step.
pub(crate) const RATELIMIT_LATENCY_MS: u64 = 12;
pub const RATELIMIT_REQUESTS_PER_S: f64 = 100.0;
pub(crate) const RATELIMIT_BURST: u32 = 30;
/// Workers of the `lab://parquet` default workload. A scan holds at most 4 requests in
/// flight (its column ranges, with `read.concurrent = 4`; one at a time on OpenDAL's
/// defaults), so 6 workers reach the lab's limit of 24 and never cross it: 6 × 4 = 24, and the
/// lab rejects above 24. The profile is then about the ranges, whatever the machine. 9.2 ran
/// 8 (8 × 4 = 32), which crossed the limit whenever the workers scanned in step: on some
/// machines the same command threw 503s and on others none. The limit has its own test, at
/// `-c 12` (48 in flight, twice the limit).
pub(crate) const PARQUET_CONCURRENCY: usize = 6;

/// The workload a `lab://NAME` target runs when no flag says otherwise (design v4 §10): what
/// `oprobe demo` runs is exactly `oprobe run lab://demo`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ScenarioDefaults {
    pub preset: Option<Preset>,
    pub dataset: Option<DatasetSpec>,
    pub warmup: Option<Duration>,
    pub duration: Option<Duration>,
    pub concurrency: Option<usize>,
    /// Key popularity (`None`: the profile's).
    pub access: Option<crate::config::Access>,
    /// Operation mix (`None`: the preset's).
    pub mix: Option<Vec<crate::config::OpSpec>>,
    /// Operator values the case starts from (`PATH`, `VALUE`), when the lab's fault shows only
    /// on a client set up that way: a pool without keep-alive (`dial`), small list pages
    /// (`listing`). Applied to the bare `lab://NAME` operator only; `--set` overrides them.
    pub operator: &'static [(&'static str, &'static str)],
}

impl Scenario {
    /// This scenario's default workload (empty: the profile defaults).
    pub(crate) fn defaults(self) -> ScenarioDefaults {
        match self {
            Scenario::Demo => ScenarioDefaults {
                preset: Some(Preset::SmallFiles),
                dataset: Some(DatasetSpec {
                    objects: 64,
                    object_size: crate::util::ByteSize::kib(64),
                    ..DatasetSpec::default()
                }),
                warmup: Some(Duration::from_millis(500)),
                duration: Some(crate::config::defaults().demo_duration.get()),
                concurrency: Some(DEMO_CONCURRENCY),
                ..Default::default()
            },
            Scenario::Throttle => ScenarioDefaults {
                concurrency: Some(THROTTLE_CONCURRENCY),
                ..Default::default()
            },
            Scenario::Parquet => ScenarioDefaults {
                preset: Some(Preset::RangeReads),
                concurrency: Some(PARQUET_CONCURRENCY),
                ..Default::default()
            },
            Scenario::RateLimit | Scenario::Queueing | Scenario::TimeVarying => {
                reads(64, crate::util::ByteSize::kib(16), 16, None)
            }
            Scenario::HotKey => reads(
                64,
                crate::util::ByteSize::kib(16),
                16,
                Some(crate::config::Access::Zipf(1.2)),
            ),
            Scenario::Noisy => reads(64, crate::util::ByteSize::kib(16), 8, None),
            Scenario::Hang => reads(64, crate::util::ByteSize::kib(64), 16, None),
            Scenario::Bandwidth => reads(32, crate::util::ByteSize::kib(512), 8, None),
            // Large objects read whole, each through one 4 MiB/s stream.
            Scenario::Lossy => ScenarioDefaults {
                duration: Some(Duration::from_secs(2)),
                ..reads(8, crate::util::ByteSize::mib(4), 4, None)
            },
            // A pool that keeps no connection: every request pays the handshake.
            Scenario::Dial => ScenarioDefaults {
                operator: &[("http.keep_alive", "false")],
                ..reads(64, crate::util::ByteSize::kib(16), 4, None)
            },
            Scenario::Churn => reads(64, crate::util::ByteSize::kib(16), 4, None),
            // Listings of 128 keys a partition, 16 keys a page: eight pages a listing.
            Scenario::Listing => ScenarioDefaults {
                operator: &[("list.limit", "16")],
                dataset: Some(DatasetSpec {
                    objects: 512,
                    object_size: crate::util::ByteSize::kib(1),
                    partitions: 4,
                    ..DatasetSpec::default()
                }),
                warmup: Some(Duration::from_millis(300)),
                concurrency: Some(4),
                mix: Some(vec![crate::config::OpSpec {
                    weight: 1,
                    op: crate::config::OpKind::List { recursive: false },
                }]),
                ..Default::default()
            },
            Scenario::Uplink => ScenarioDefaults {
                preset: Some(Preset::LargeObjects),
                concurrency: Some(4),
                ..Default::default()
            },
            _ => ScenarioDefaults::default(),
        }
    }

    /// Set this scenario's default workload on `p` (flags applied afterwards win).
    pub(crate) fn apply_defaults(self, p: &mut Profile) {
        let d = self.defaults();
        let w = &mut p.workload;
        if let Some(pr) = d.preset {
            w.preset = pr;
            w.mix.clear();
            w.dataset = None;
        }
        if let Some(ds) = d.dataset {
            w.dataset = Some(ds);
        }
        if let Some(v) = d.warmup {
            w.warmup = crate::util::HumanDuration(v);
        }
        if let Some(v) = d.duration {
            w.duration = crate::util::HumanDuration(v);
        }
        if let Some(a) = d.access {
            w.access = a;
        }
        if let Some(m) = d.mix {
            w.mix = m;
        }
        if let Some(c) = d.concurrency {
            p.workload.concurrency = c;
        }
        // The case's client, on the operator the URL alone names (an operator file says its
        // own).
        if p.operator == crate::operator::OperatorSpec::from_url(p.operator.url.clone()) {
            for (path, value) in d.operator {
                p.operator
                    .set(path, value)
                    .expect("a lab's operator default is a valid edit");
            }
        }
    }

    /// The scenario a `lab://NAME[/root]` URL names (`None`: not a lab URL, or unknown).
    pub(crate) fn of_url(url: &str) -> Option<Scenario> {
        let lower = url.trim().to_ascii_lowercase();
        let rest = lower.strip_prefix("lab://")?;
        let name = rest.split(['/', '?', '#']).next().unwrap_or_default();
        crate::input::lab_scenario(name).ok()
    }
}

/// A read-only workload over `objects` objects of `size` (the limit scenarios' default).
fn reads(
    objects: usize,
    size: crate::util::ByteSize,
    concurrency: usize,
    access: Option<crate::config::Access>,
) -> ScenarioDefaults {
    ScenarioDefaults {
        preset: Some(Preset::SmallFiles),
        dataset: Some(DatasetSpec {
            objects,
            object_size: size,
            ..DatasetSpec::default()
        }),
        warmup: Some(Duration::from_millis(300)),
        duration: Some(Duration::from_secs(3)),
        concurrency: Some(concurrency),
        access,
        mix: Some(vec![crate::config::OpSpec {
            weight: 1,
            op: crate::config::OpKind::Read { size: None },
        }]),
        operator: &[],
    }
}

/// Bucket name of `lab://` targets.
pub(crate) const LAB_BUCKET: &str = "lab";

/// [`shared`] speaking `proto` (one server per scenario and protocol).
pub(crate) fn shared_with(scenario: Scenario, proto: LabProto) -> Result<&'static LabHandle> {
    use std::sync::{Mutex, OnceLock};
    type Servers = HashMap<(Scenario, LabProto), &'static LabHandle>;
    static SERVERS: OnceLock<Mutex<Servers>> = OnceLock::new();
    let mut m = SERVERS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(h) = m.get(&(scenario, proto)) {
        return Ok(h);
    }
    let mut config = scenario.config();
    proto.apply(&mut config);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name(format!("oprobe-lab-{}", scenario.name()))
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("oprobe-lab")
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx.send(Err(anyhow::Error::from(e)));
                    return;
                }
            };
            rt.block_on(async move {
                let res = LabServer::spawn("127.0.0.1:0", config).await;
                let ok = res.is_ok();
                let _ = tx.send(res);
                if ok {
                    std::future::pending::<()>().await;
                }
            });
        })?;
    let handle = rx
        .recv()
        .map_err(|_| anyhow::anyhow!("the lab server thread exited"))??;
    let h: &'static LabHandle = Box::leak(Box::new(handle));
    m.insert((scenario, proto), h);
    Ok(h)
}

impl LabConfig {
    pub fn clean_https_h2() -> Self {
        Self {
            enable_tls: true,
            enable_http2: true,
            throttle_status_code: 503,
            ..Default::default()
        }
    }
}

/// Live handle to a running [`LabServer`] instance.
pub struct LabHandle {
    pub addr: SocketAddr,
    pub endpoint_url: String,
    store: Arc<S3Store>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl LabHandle {
    /// Update fault-injection parameters dynamically at runtime.
    #[cfg(test)]
    pub(crate) fn update_faults(&self, next: LabConfig) {
        if let Ok(mut f) = self.store.faults.write() {
            *f = next;
        }
    }

    /// Keys of the objects currently stored (`bucket/key`).
    pub fn stored_keys(&self) -> Vec<String> {
        self.store
            .objects
            .read()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Multipart uploads started and neither completed nor aborted.
    pub fn open_uploads(&self) -> usize {
        self.store.uploads.read().map(|m| m.len()).unwrap_or(0)
    }

    /// The multipart requests served so far.
    pub fn multipart_counts(&self) -> MultipartCounts {
        let c = &self.store.multipart;
        let get = |n: &AtomicU64| n.load(Ordering::Relaxed);
        MultipartCounts {
            created: get(&c.created),
            parts: get(&c.parts),
            part_bytes: get(&c.part_bytes),
            completed: get(&c.completed),
            aborted: get(&c.aborted),
        }
    }

    /// Number of stored objects currently alive in the S3 testbed (used to prove zero leaked data after cleanup).
    pub fn stored_object_count(&self) -> usize {
        self.store.objects.read().map(|m| m.len()).unwrap_or(0)
    }

    /// Total `429`/`503` throttle responses emitted by this server.
    pub fn emitted_throttles(&self) -> u64 {
        self.store.emitted_throttles.load(Ordering::Relaxed)
    }

    /// Profile targeting this lab server (credentials are dummies; TLS trusts the lab CA).
    pub fn profile(&self, bucket: &str) -> Profile {
        let mut opts = BTreeMap::new();
        opts.insert("region".to_owned(), "us-east-1".to_owned());
        opts.insert("endpoint".to_owned(), self.endpoint_url.clone());
        opts.insert("access_key_id".to_owned(), "oprobe-lab".to_owned());
        opts.insert(
            "secret_access_key".to_owned(),
            "oprobe-lab-secret".to_owned(),
        );
        opts.insert("disable_config_load".to_owned(), "true".to_owned());
        if self.endpoint_url.starts_with("https://") {
            opts.insert("ca_cert_pem".to_owned(), lab_ca_pem().to_owned());
        }
        let mut op = crate::operator::OperatorSpec::from_url(format!("s3://{bucket}/bench"));
        op.options = opts;
        op.http.proxy = Some("none".to_owned());
        Profile::from_operator(op)
    }

    /// Total requests served.
    pub fn requests_served(&self) -> u64 {
        self.store.req_seq.load(Ordering::Relaxed)
    }
}

impl Drop for LabHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// How long a client has to complete its TLS handshake: a client that connects and says
/// nothing would otherwise hold its connection, and its slot under the connection cap, forever
/// (hyper's header-read timeout starts after the handshake).
const TLS_HANDSHAKE_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(10)
};

/// Spawn an ephemeral or bound S3-compatible HTTP/HTTPS chaos server.
pub struct LabServer;

impl LabServer {
    /// Spawn with the default `LabLimits` (loopback only).
    pub async fn spawn(bind_addr: &str, faults: LabConfig) -> Result<LabHandle> {
        Self::spawn_with(bind_addr, faults, LabLimits::default()).await
    }

    /// Spawn with explicit exposure limits.
    pub(crate) async fn spawn_with(
        bind_addr: &str,
        mut faults: LabConfig,
        limits: LabLimits,
    ) -> Result<LabHandle> {
        fine_timers();
        if faults.throttle_status_code == 0 {
            faults.throttle_status_code = 503;
        }
        if let Ok(addr) = bind_addr.parse::<SocketAddr>() {
            caps::check_bind(addr, limits.allow_remote)?;
        } else {
            for addr in tokio::net::lookup_host(bind_addr).await? {
                caps::check_bind(addr, limits.allow_remote)?;
            }
        }
        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;
        caps::check_bind(local_addr, limits.allow_remote)?;
        let connections = Arc::new(tokio::sync::Semaphore::new(limits.max_connections.max(1)));

        let tls_acceptor = if faults.enable_tls {
            let pem = lab_tls();
            Some(if faults.h2_only {
                tls::acceptor_alpn(&pem.cert_pem, &pem.key_pem, &[b"h2"])?
            } else {
                tls::acceptor(&pem.cert_pem, &pem.key_pem, faults.enable_http2)?
            })
        } else {
            None
        };

        let scheme = if faults.enable_tls { "https" } else { "http" };
        // Advertise the address actually bound. `localhost` would make clients try the other
        // address family first (`::1` vs `127.0.0.1`), which costs a Happy Eyeballs fallback on
        // every new connection — reqwest waits 300 ms, and Windows takes ~2 s to refuse `::1`.
        let advertised = if local_addr.ip().is_unspecified() {
            std::net::SocketAddr::new(
                if local_addr.is_ipv6() {
                    std::net::Ipv6Addr::LOCALHOST.into()
                } else {
                    std::net::Ipv4Addr::LOCALHOST.into()
                },
                local_addr.port(),
            )
        } else {
            local_addr
        };
        let endpoint_url = format!("{scheme}://{advertised}");

        let store = Arc::new(S3Store::new(faults.clone(), limits));

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let store_bg = store.clone();
        let allow_h2 = faults.enable_http2;
        let handshake_delay = faults.handshake_delay;
        let keep_alive = !faults.close_connections;

        tokio::spawn(async move {
            let mut accept_errors = 0u32;
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        break;
                    }
                    accepted = listener.accept() => {
                        let (tcp, _peer) = match accepted {
                            Ok(a) => {
                                accept_errors = 0;
                                a
                            }
                            Err(_) => {
                                // Out of descriptors (EMFILE) or memory: accepting again at
                                // once fails again, in a busy loop. Back off, longer while it
                                // lasts, so connections that close free what is missing.
                                accept_errors = (accept_errors + 1).min(6);
                                tokio::time::sleep(Duration::from_millis(5 << accept_errors))
                                    .await;
                                continue;
                            }
                        };
                        // Over the connection cap: close it at once.
                        let Ok(permit) = connections.clone().try_acquire_owned() else {
                            drop(tcp);
                            continue;
                        };
                        let _ = tcp.set_nodelay(true);
                        let st = store_bg.clone();
                        let tls_acc = tls_acceptor.clone();

                        let handshake = handshake_delay;
                        tokio::spawn(async move {
                            let _permit = permit;
                            if !handshake.is_zero() {
                                tokio::time::sleep(handshake).await;
                            }
                            let svc = service_fn(move |req| serve_s3_request(req, st.clone()));
                            let mut builder = AutoServerBuilder::new(TokioExecutor::new());
                            builder.http2().adaptive_window(true);
                            // A timer enables hyper's 30 s header-read timeout (slow clients
                            // cannot hold a connection open forever before sending a request).
                            builder.http1().timer(hyper_util::rt::TokioTimer::new());
                            if !allow_h2 {
                                let io_plain_or_tls = tls_acc;
                                if let Some(acc) = io_plain_or_tls {
                                    if let Ok(Ok(tls_s)) =
                                        tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acc.accept(tcp))
                                            .await
                                    {
                                        let _ = hyper::server::conn::http1::Builder::new()
                                            .timer(hyper_util::rt::TokioTimer::new())
                                            .keep_alive(keep_alive)
                                            .serve_connection(TokioIo::new(tls_s), svc)
                                            .await;
                                    }
                                } else {
                                    let _ = hyper::server::conn::http1::Builder::new()
                                        .timer(hyper_util::rt::TokioTimer::new())
                                        .keep_alive(keep_alive)
                                        .serve_connection(TokioIo::new(tcp), svc)
                                        .await;
                                }
                                return;
                            }

                            if let Some(acc) = tls_acc {
                                if let Ok(Ok(tls_s)) =
                                    tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acc.accept(tcp)).await
                                {
                                    let _ = builder.serve_connection(TokioIo::new(tls_s), svc).await;
                                }
                            } else {
                                let _ = builder.serve_connection(TokioIo::new(tcp), svc).await;
                            }
                        });
                    }
                }
            }
        });

        Ok(LabHandle {
            addr: local_addr,
            endpoint_url,
            store,
            shutdown_tx: Some(shutdown_tx),
        })
    }
}

/// The request id the lab answers with: its sequence number, and the requests the lab had in
/// flight when this one arrived, itself included (`oprobe-s3-req-000123-at-17`). The trace
/// keeps the id, so a test reads the server's own level next to the client's.
pub(crate) fn lab_request_id(seq: u64, inflight: usize) -> String {
    format!("oprobe-s3-req-{seq:06}-at-{inflight}")
}

/// The server's in-flight level at a request's arrival, from a lab request id
/// (`lab_request_id`); `None` for any other id.
pub fn lab_inflight_at(request_id: &str) -> Option<usize> {
    request_id
        .strip_prefix("oprobe-s3-req-")?
        .split_once("-at-")?
        .1
        .parse()
        .ok()
}

#[cfg(test)]
mod cert_tests {
    use super::*;

    /// The lab's request id carries its own in-flight level at the request's arrival.
    #[test]
    fn a_lab_request_id_says_what_the_lab_had_in_flight() {
        let id = lab_request_id(123, 17);
        assert_eq!(id, "oprobe-s3-req-000123-at-17");
        assert_eq!(lab_inflight_at(&id), Some(17));
        assert_eq!(lab_inflight_at("oprobe-s3-req-000123"), None);
        assert_eq!(lab_inflight_at("4442587FB7D0A2F9"), None);
    }

    #[test]
    fn parses_the_lab_certificate_chain() {
        use rustls_pki_types::pem::PemObject;
        let pem = lab_ca_pem();
        let ders: Vec<rustls_pki_types::CertificateDer<'static>> =
            rustls_pki_types::CertificateDer::pem_slice_iter(pem.as_bytes())
                .collect::<Result<_, _>>()
                .unwrap();
        let chain = crate::net::tlsinfo::CertChain::from_der(&ders);
        assert_eq!(chain.certs.len(), 1);
        let c = &chain.certs[0];
        assert_eq!(c.subject, "oprobe lab CA (generated)");
        assert_eq!(c.issuer, c.subject);
        assert!((28..=31).contains(&c.expires_in_days), "{c:?}");
        assert!(c.not_after.ends_with('Z'));
        assert_eq!(chain.total_bytes, c.der_bytes);
        assert_eq!(chain.min_expiry_days(), Some(c.expires_in_days));
    }

    #[test]
    fn concurrent_store_reservations_never_exceed_cap_or_leak_on_drop() {
        let store = S3Store::new(
            LabConfig::default(),
            LabLimits {
                max_store_bytes: 100,
                ..LabLimits::default()
            },
        );
        // Two concurrent 60 B uploads against a 100 B cap: only the first is admitted while
        // in flight, even before anything enters `store.objects`.
        let g1 = store
            .usage
            .try_reserve(&store, 60, 100)
            .expect("first fits");
        assert!(store.usage.try_reserve(&store, 60, 100).is_err());
        // Dropping `g1` (e.g. a throttled or aborted upload) releases the reservation cleanly.
        drop(g1);
        let g2 = store
            .usage
            .try_reserve(&store, 60, 100)
            .expect("released after drop");
        store.objects.write().unwrap().insert(
            "b/k".into(),
            s3::StoredObject::new(bytes::Bytes::from(vec![0u8; 60]), "\"0\"".into()),
        );
        g2.commit();
        assert!(store.usage.try_reserve(&store, 50, 100).is_err());
        assert!(store.usage.try_reserve(&store, 40, 100).is_ok());
    }
}

/// The lab's limits on what a client sends, over raw HTTP/1.1 (v11.1 review L1, L2, and the
/// lab's own robustness).
#[cfg(test)]
mod body_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Send `head` and `body` on a new connection, then read the response until the server
    /// closes or `wait` passes.
    async fn exchange(addr: SocketAddr, head: &str, body: &[u8], wait: Duration) -> String {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(head.as_bytes()).await.unwrap();
        let _ = s.write_all(body).await;
        let mut out = Vec::new();
        let _ = tokio::time::timeout(wait, s.read_to_end(&mut out)).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    async fn put(addr: SocketAddr, key: &str, data: &[u8]) -> String {
        let head = format!(
            "PUT /b/{key} HTTP/1.1\r\nhost: lab\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            data.len()
        );
        exchange(addr, &head, data, Duration::from_secs(5)).await
    }

    async fn get(addr: SocketAddr, key: &str) -> String {
        let head = format!("GET /b/{key} HTTP/1.1\r\nhost: lab\r\nconnection: close\r\n\r\n");
        exchange(addr, &head, b"", Duration::from_secs(5)).await
    }

    /// One chunk of `n` bytes in chunked transfer coding (no terminating chunk).
    fn chunk(n: usize) -> Vec<u8> {
        let mut c = format!("{n:x}\r\n").into_bytes();
        c.extend(std::iter::repeat_n(b'<', n));
        c.extend_from_slice(b"\r\n");
        c
    }

    /// L2: a PUT whose body never fully arrives (a client cancelled by a timeout) stored what
    /// it had read, empty or truncated, over the object. It must store nothing.
    #[tokio::test]
    async fn a_cancelled_put_does_not_overwrite_the_object() {
        for rate in [None, Some(100_000)] {
            let lab = LabServer::spawn(
                "127.0.0.1:0",
                LabConfig {
                    upload_stream_kib_s: rate,
                    ..LabConfig::default()
                },
            )
            .await
            .unwrap();
            assert!(
                put(lab.addr, "k", b"hello")
                    .await
                    .starts_with("HTTP/1.1 200")
            );
            // 100 bytes promised, 10 sent, then the client goes away.
            let head = "PUT /b/k HTTP/1.1\r\nhost: lab\r\ncontent-length: 100\r\n\r\n";
            exchange(lab.addr, head, &[b'x'; 10], Duration::from_millis(1)).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            let r = get(lab.addr, "k").await;
            assert!(r.ends_with("hello"), "rate {rate:?}: {r}");
        }
    }

    /// L1: a chunked batch delete (no Content-Length) was collected without a limit.
    #[tokio::test]
    async fn a_control_body_over_its_limit_is_refused() {
        let lab = LabServer::spawn("127.0.0.1:0", LabConfig::default())
            .await
            .unwrap();
        let head = "POST /b?delete HTTP/1.1\r\nhost: lab\r\ntransfer-encoding: chunked\r\n\r\n";
        let mut body = Vec::new();
        for _ in 0..(caps::MAX_CONTROL_BODY_BYTES as usize / (64 << 10) + 2) {
            body.extend(chunk(64 << 10));
        }
        body.extend_from_slice(b"0\r\n\r\n");
        let r = exchange(lab.addr, head, &body, Duration::from_secs(5)).await;
        assert!(r.starts_with("HTTP/1.1 400"), "{}", &r[..r.len().min(300)]);
    }

    /// L1: a copy's body (it should have none) was read whole into memory, uncounted.
    #[tokio::test]
    async fn a_copy_with_a_body_over_the_control_limit_is_refused() {
        let lab = LabServer::spawn("127.0.0.1:0", LabConfig::default())
            .await
            .unwrap();
        assert!(
            put(lab.addr, "src", b"data")
                .await
                .starts_with("HTTP/1.1 200")
        );
        let head = "PUT /b/dst HTTP/1.1\r\nhost: lab\r\nx-amz-copy-source: /b/src\r\n\
                    transfer-encoding: chunked\r\n\r\n";
        let mut body = Vec::new();
        for _ in 0..(caps::MAX_CONTROL_BODY_BYTES as usize / (64 << 10) + 2) {
            body.extend(chunk(64 << 10));
        }
        body.extend_from_slice(b"0\r\n\r\n");
        let r = exchange(lab.addr, head, &body, Duration::from_secs(5)).await;
        assert!(r.starts_with("HTTP/1.1 400"), "{}", &r[..r.len().min(300)]);
        assert!(get(lab.addr, "dst").await.starts_with("HTTP/1.1 404"));
    }

    /// v11.2 review: an UploadPartCopy (a part with a copy source) was admitted as a copy,
    /// which carries no object data, and then read whole like an upload: neither the limit of a
    /// control body nor the store's applied. The lab does not copy parts, and says so.
    #[tokio::test]
    async fn an_upload_part_copy_stores_nothing_and_its_body_is_bounded() {
        let lab = LabServer::spawn("127.0.0.1:0", LabConfig::default())
            .await
            .unwrap();
        let head = "POST /b/dst?uploads HTTP/1.1\r\nhost: lab\r\ncontent-length: 0\r\n\
                    connection: close\r\n\r\n";
        let r = exchange(lab.addr, head, b"", Duration::from_secs(5)).await;
        let id = r.split("<UploadId>").nth(1).unwrap();
        let id = id.split("</UploadId>").next().unwrap();
        let head = format!(
            "PUT /b/dst?uploadId={id}&partNumber=1 HTTP/1.1\r\nhost: lab\r\n\
             x-amz-copy-source: /b/src\r\nconnection: close\r\n\
             transfer-encoding: chunked\r\n\r\n"
        );
        let body = |chunks: usize| {
            let mut b: Vec<u8> = (0..chunks).flat_map(|_| chunk(64 << 10)).collect();
            b.extend_from_slice(b"0\r\n\r\n");
            b
        };
        let over = caps::MAX_CONTROL_BODY_BYTES as usize / (64 << 10) + 2;
        for (chunks, status) in [(over, "HTTP/1.1 400"), (0, "HTTP/1.1 501")] {
            let r = exchange(lab.addr, &head, &body(chunks), Duration::from_secs(5)).await;
            assert!(
                r.starts_with(status),
                "{chunks}: {}",
                &r[..r.len().min(300)]
            );
        }
        assert_eq!(lab.multipart_counts().part_bytes, 0);
    }

    /// v11.2 review: a response under the per-stream bandwidth cap was due by the time since
    /// its start, so a reader that paused got everything it had missed at once afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_paused_reader_banks_no_bandwidth() {
        const MIB: usize = 1 << 20;
        const RATE_MIB_S: usize = 32;
        let lab = LabServer::spawn(
            "127.0.0.1:0",
            LabConfig {
                stream_bandwidth_kib_s: Some((RATE_MIB_S * 1024) as u64),
                ..LabConfig::default()
            },
        )
        .await
        .unwrap();
        let r = put(lab.addr, "k", &vec![7u8; 64 * MIB]).await;
        assert!(r.starts_with("HTTP/1.1 200"));
        // A small receive buffer, so the server stops writing soon after the reader does.
        let s = tokio::net::TcpSocket::new_v4().unwrap();
        s.set_recv_buffer_size(64 << 10).unwrap();
        let mut s = s.connect(lab.addr).await.unwrap();
        s.write_all(b"GET /b/k HTTP/1.1\r\nhost: lab\r\nconnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut buf = vec![0u8; 256 << 10];
        let mut got = s.read(&mut buf).await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let resumed = std::time::Instant::now();
        loop {
            let n = s.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            got += n;
        }
        let took = resumed.elapsed();
        assert!(got > 64 * MIB, "{got}");
        // All but what the socket buffers held (at most a few MiB) goes at the rate.
        let least = Duration::from_secs_f64((64 - 12) as f64 / RATE_MIB_S as f64);
        assert!(took >= least, "{took:?} for the rest, at least {least:?}");
    }

    /// L1: a throttled or failed request's body was collected whole before the answer. It is
    /// read (not kept) up to the limit, and past it the connection closes.
    #[tokio::test]
    async fn a_faulted_requests_body_is_not_read_past_its_limit() {
        let lab = LabServer::spawn(
            "127.0.0.1:0",
            LabConfig {
                throttle_every_n_requests: Some(1),
                ..LabConfig::default()
            },
        )
        .await
        .unwrap();
        let head = "POST /b?delete HTTP/1.1\r\nhost: lab\r\ntransfer-encoding: chunked\r\n\r\n";
        let mut body = Vec::new();
        for _ in 0..(caps::MAX_CONTROL_BODY_BYTES as usize / (64 << 10) + 2) {
            body.extend(chunk(64 << 10));
        }
        let r = exchange(lab.addr, head, &body, Duration::from_secs(5)).await;
        assert!(r.starts_with("HTTP/1.1 503"), "{}", &r[..r.len().min(300)]);
        assert!(r.to_ascii_lowercase().contains("connection: close"), "{r}");
    }

    /// A malformed or reversed range is ignored (RFC 9110 §14.2, as S3 does): the whole object,
    /// 200. A range that starts past the end is still 416.
    #[tokio::test]
    async fn a_malformed_range_is_ignored() {
        let lab = LabServer::spawn("127.0.0.1:0", LabConfig::default())
            .await
            .unwrap();
        assert!(
            put(lab.addr, "k", b"0123456789")
                .await
                .starts_with("HTTP/1.1 200")
        );
        let ranged = |range: &'static str| async move {
            let head = format!(
                "GET /b/k HTTP/1.1\r\nhost: lab\r\nrange: {range}\r\nconnection: close\r\n\r\n"
            );
            exchange(lab.addr, &head, b"", Duration::from_secs(5)).await
        };
        for bad in ["bytes=5-2", "bytes=x-3", "items=0-3", "bytes=3"] {
            let r = ranged(bad).await;
            assert!(r.starts_with("HTTP/1.1 200"), "{bad}: {r}");
            assert!(r.ends_with("0123456789"), "{bad}: {r}");
        }
        assert!(ranged("bytes=2-4").await.starts_with("HTTP/1.1 206"));
        assert!(ranged("bytes=10-").await.starts_with("HTTP/1.1 416"));
    }

    /// A TLS client that never says hello held its connection, and its slot under the
    /// connection cap, forever. The handshake has a deadline.
    #[tokio::test]
    async fn a_silent_tls_client_is_dropped() {
        let lab = LabServer::spawn(
            "127.0.0.1:0",
            LabConfig {
                enable_tls: true,
                ..LabConfig::default()
            },
        )
        .await
        .unwrap();
        let mut s = tokio::net::TcpStream::connect(lab.addr).await.unwrap();
        let mut buf = [0u8; 16];
        let read = tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT * 3, s.read(&mut buf)).await;
        assert!(matches!(read, Ok(Ok(0)) | Ok(Err(_))), "{read:?}");
    }
}
