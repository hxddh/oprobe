//! The operator spec (`op.toml`, `oprobe.operator/6`, design v6 §8): one value that names an
//! OpenDAL service, its layer stack and its read/write and HTTP options.
//!
//! The same value
//! - builds the operator oprobe measures (`build`),
//! - is what `--set PATH=VALUE` changes ([`OperatorSpec::set`]),
//! - and renders the difference between two operators as Rust builder code and as TOML
//!   ([`diff`]).
//!
//! ```toml
//! url = "s3://bucket/prefix"
//! [options]
//! region = "eu-west-1"
//! [layers]
//! concurrent_limit = { http = 24 }
//! retry = { max_times = 3, jitter = true, min_delay = "50ms", max_delay = "5s" }
//! timeout = { op = "30s", io = "10s" }
//! tail_cut = { percentile = 95 }
//! throttle = { bandwidth = "100MiB", burst = "16MiB" }
//! cache = { memory = "256MiB" }
//! [read]
//! chunk = "8MiB"
//! concurrent = 4
//! gap = "64KiB"
//! [write]
//! chunk = "8MiB"
//! concurrent = 4
//! [http]
//! version = "auto"
//! keep_alive = true
//! ```
//!
//! **Layers.** The defaults are OpenDAL's, plus `retry` and `timeout` (OpenDAL's own
//! recommendation): a key that is absent from `[layers]` keeps its default (on for `retry` and
//! `timeout`, off for the others), `false` (or `--set layers.NAME=off`) takes the layer out of
//! the stack, `true` puts it in with its default parameters.

pub(crate) mod build;
pub mod diff;
pub mod fields;
pub mod resolve;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::errors::{ErrorCode, OprobeError};
use crate::net::HttpVersion;
use crate::util::{ByteSize, HumanDuration};

pub(crate) use diff::OperatorDiff;

/// `TailCutLayer` sets no deadline before its first `min_samples` (32) successful calls: an
/// operator that carries it is measured only after this warm-up, by `run` and by `prove`'s
/// trials alike (9.10 V1), which gives the layer its samples at any rate above 16 calls/s.
/// OpenDAL 0.59 also ignored every latency of the layer's first 10 s, and 9.10–9.12 warmed up
/// for 11.5 s; 0.60 counts them from the start.
pub(crate) const TAIL_CUT_WARMUP: std::time::Duration = std::time::Duration::from_secs(2);

/// One OpenDAL operator: service, layers, read/write options, HTTP client settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OperatorSpec {
    /// The service: any OpenDAL scheme oprobe is built with (`s3://bucket/prefix`,
    /// `gcs://bucket`, `fs:///tmp/x`, `memory://`), or `lab://SCENARIO` for the local lab.
    pub url: String,
    /// OpenDAL service options (checked against the service). Values may reference
    /// environment variables as `${NAME}`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, String>,
    /// The layer stack.
    #[serde(default, skip_serializing_if = "Layers::is_default")]
    pub layers: Layers,
    /// `read_with(path)` / `reader_with(path)` options.
    #[serde(default, skip_serializing_if = "ReadOptions::is_default")]
    pub read: ReadOptions,
    /// `writer_with(path)` options.
    #[serde(default, skip_serializing_if = "WriteOptions::is_default")]
    pub write: WriteOptions,
    /// `lister_with(path)` options.
    #[serde(default, skip_serializing_if = "ListOptions::is_default")]
    pub list: ListOptions,
    /// The `HttpFetch` client's settings.
    #[serde(default, skip_serializing_if = "HttpOptions::is_default")]
    pub http: HttpOptions,
}

/// The layer stack: each key is one OpenDAL layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Layers {
    /// `ConcurrentLimitLayer` (off by default).
    #[serde(
        default,
        deserialize_with = "layer::de_off",
        serialize_with = "layer::ser_off",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<ConcurrentLimit>")]
    pub concurrent_limit: Option<ConcurrentLimit>,
    /// `RetryLayer` (on by default).
    #[serde(
        default = "layer::some_default",
        deserialize_with = "layer::de_on",
        serialize_with = "layer::ser_on",
        skip_serializing_if = "layer::is_some_default"
    )]
    #[schemars(with = "Option<Retry>")]
    pub retry: Option<Retry>,
    /// `TimeoutLayer` (on by default).
    #[serde(
        default = "layer::some_default",
        deserialize_with = "layer::de_on",
        serialize_with = "layer::ser_on",
        skip_serializing_if = "layer::is_some_default"
    )]
    #[schemars(with = "Option<Timeout>")]
    pub timeout: Option<Timeout>,
    /// `TailCutLayer` (off by default).
    #[serde(
        default,
        deserialize_with = "layer::de_off",
        serialize_with = "layer::ser_off",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<TailCut>")]
    pub tail_cut: Option<TailCut>,
    /// `AimdLayer`: request rates that adapt to the service's throttling (off by default).
    #[serde(
        default,
        deserialize_with = "layer::de_off",
        serialize_with = "layer::ser_off",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<Aimd>")]
    pub aimd: Option<Aimd>,
    /// `ThrottleLayer` (off by default).
    #[serde(
        default,
        deserialize_with = "layer::de_off",
        serialize_with = "layer::ser_off",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<Throttle>")]
    pub throttle: Option<Throttle>,
    /// `CacheLayer` over an in-memory foyer cache (off by default).
    #[serde(
        default,
        deserialize_with = "layer::de_off",
        serialize_with = "layer::ser_off",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<Cache>")]
    pub cache: Option<Cache>,
}

impl Default for Layers {
    fn default() -> Self {
        Self {
            concurrent_limit: None,
            retry: Some(Retry::default()),
            timeout: Some(Timeout::default()),
            tail_cut: None,
            aimd: None,
            throttle: None,
            cache: None,
        }
    }
}

impl Layers {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `ConcurrentLimitLayer`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConcurrentLimit {
    /// HTTP requests in flight (`with_http_concurrent_limit`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<usize>,
    /// Operations in flight (`ConcurrentLimitLayer::new`; unset: unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operations: Option<usize>,
}

/// `RetryLayer` (OpenDAL's defaults: 3 times, 1 s to 60 s, factor 2, no jitter).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Retry {
    pub max_times: usize,
    pub jitter: bool,
    pub min_delay: HumanDuration,
    pub max_delay: HumanDuration,
    // Written as typed (`1.1`, not the f32's `1.100000023841858`, 9.10 F8).
    #[serde(serialize_with = "f32_as_typed")]
    pub factor: f32,
}

/// An `f32` serialized as the shortest decimal that reads back as it (`1.1`), not widened
/// to `f64` digit for digit.
fn f32_as_typed<S: serde::Serializer>(v: &f32, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_f64(v.to_string().parse::<f64>().unwrap_or(*v as f64))
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            max_times: 3,
            jitter: false,
            min_delay: HumanDuration::secs(1),
            max_delay: HumanDuration::secs(60),
            factor: 2.0,
        }
    }
}

impl Retry {
    /// How long a service can be away before the attempts of an operation run out: the waits
    /// between them (jitter only adds to them).
    pub(crate) fn outlasts(&self) -> std::time::Duration {
        let max = self.max_delay.get().as_secs_f64();
        let mut wait = self.min_delay.get().as_secs_f64();
        let mut all = 0.0;
        // No sum worth telling apart is beyond a day.
        for _ in 0..self.max_times.min(100_000) {
            all += wait.min(max);
            wait *= f64::from(self.factor.max(1.0));
            if all > 86_400.0 {
                break;
            }
        }
        std::time::Duration::from_secs_f64(all.min(86_400.0))
    }
}

/// `TimeoutLayer` (OpenDAL's defaults: 60 s per operation, 10 s per I/O).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Timeout {
    /// `with_timeout`: one operation.
    pub op: HumanDuration,
    /// `with_io_timeout`: one read or write call.
    pub io: HumanDuration,
}

impl Default for Timeout {
    fn default() -> Self {
        Self {
            op: HumanDuration::secs(60),
            io: HumanDuration::secs(10),
        }
    }
}

/// `TailCutLayer`: cancel (and, through `RetryLayer`, re-issue) a request slower than the
/// `percentile` of the recent latencies × `safety_factor`, the deadline clamped to
/// `[min_deadline, max_deadline]`.
///
/// The defaults are what oprobe measures with, not OpenDAL's (1.3, 200 samples, 500 ms, 30 s):
/// a shorter warm-up and floor so that short runs can see the layer work, and a ceiling at the
/// timeout that severs the same calls. Generated Rust spells out every value that differs from OpenDAL's default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct TailCut {
    /// The latency percentile the deadline follows (50..99).
    pub percentile: u8,
    /// The deadline = percentile × this factor (1..5).
    pub safety_factor: f64,
    /// Latencies recorded before the layer cuts anything.
    pub min_samples: usize,
    /// The shortest deadline.
    pub min_deadline: HumanDuration,
    /// The longest deadline (unset: the shorter of `layers.timeout.op` and `layers.timeout.io`,
    /// the timeouts that sever the calls this layer times; 60 s without the timeout layer).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_deadline: Option<HumanDuration>,
    /// The sliding window of latencies (at most 120 s).
    pub window: HumanDuration,
}

impl Default for TailCut {
    fn default() -> Self {
        Self {
            percentile: 95,
            safety_factor: 1.5,
            min_samples: 32,
            min_deadline: HumanDuration(Duration::from_millis(50)),
            max_deadline: None,
            window: HumanDuration::secs(60),
        }
    }
}

impl TailCut {
    /// The parameters applied when the timeout layer severs a call after `call_timeout`
    /// ([`OperatorSpec::call_timeout`]): unless `max_deadline` is given, the deadline's ceiling
    /// is that timeout, so the layer never reports a deadline it cannot reach (and never one
    /// below `min_deadline`, which OpenDAL's clamp would panic on).
    pub(crate) fn params(&self, call_timeout: Duration) -> crate::engine::stack::TailCutParams {
        let min_deadline = self.min_deadline.get();
        crate::engine::stack::TailCutParams {
            percentile: self.percentile,
            safety_factor: self.safety_factor,
            min_samples: self.min_samples,
            min_deadline,
            max_deadline: self
                .max_deadline
                .map_or(call_timeout.max(min_deadline), HumanDuration::get),
            window: self.window.get(),
        }
    }
}

/// `AimdLayer` (OpenDAL 0.60): each category of requests (reads and stats, writes, deletes,
/// lists) gets a token bucket whose rate is halved after a second with a 429 or 503 response,
/// and raised by `additive_increment` after a busy second without one, within
/// `min_rate..=max_rate` requests per second. The defaults are OpenDAL's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Aimd {
    /// The highest rate, requests per second per category.
    pub max_rate: f64,
    /// The lowest rate, requests per second per category.
    pub min_rate: f64,
    /// Requests per second added after a second without throttling.
    pub additive_increment: f64,
    /// Requests admitted at once (each bucket's capacity).
    pub burst: u32,
}

impl Default for Aimd {
    fn default() -> Self {
        Self {
            max_rate: 5000.0,
            min_rate: 1.0,
            additive_increment: 300.0,
            burst: 100,
        }
    }
}

/// `ThrottleLayer` (bytes per second, and the largest burst).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Throttle {
    pub bandwidth: ByteSize,
    pub burst: ByteSize,
}

impl Default for Throttle {
    fn default() -> Self {
        Self {
            bandwidth: ByteSize::mib(100),
            burst: ByteSize::mib(16),
        }
    }
}

/// `CacheLayer` over an in-memory foyer cache of `memory` bytes of data: a read caches the
/// aligned 1 MiB chunks it touches (OpenDAL 0.60; 9.x's `FoyerLayer` cached whole objects).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Cache {
    pub memory: ByteSize,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            memory: ByteSize::mib(256),
        }
    }
}

/// `read_with` / `reader_with` options (unset: OpenDAL's default).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk: Option<ByteSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrent: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<ByteSize>,
}

impl ReadOptions {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `writer_with` options (unset: OpenDAL's default).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk: Option<ByteSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrent: Option<usize>,
}

impl WriteOptions {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `lister_with` options (unset: OpenDAL's default, the service's largest page).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListOptions {
    /// Keys per page: every page is a request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl ListOptions {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Services OpenDAL serves without an HTTP client.
const NO_HTTP_SCHEMES: [&str; 2] = ["memory", "fs"];

/// The HTTP client (OpenDAL's reqwest `HttpFetch`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct HttpOptions {
    /// `auto` (OpenDAL's default: HTTP/1.1), `h1` or `h2`.
    pub version: HttpVersion,
    /// Reuse connections.
    pub keep_alive: bool,
    /// Egress proxy URL; `none` ignores HTTPS_PROXY/HTTP_PROXY (unset: the environment).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    /// An extra PEM CA bundle to trust.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ca_cert: Option<PathBuf>,
    /// Skip TLS certificate verification (self-signed development endpoints only).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub insecure: bool,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            version: HttpVersion::Auto,
            keep_alive: true,
            proxy: None,
            ca_cert: None,
            insecure: false,
        }
    }
}

impl HttpOptions {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// (De)serialization of a layer key: absent → its default, `false` → off, `true` → on with
/// default parameters, a table → on with those parameters.
mod layer {
    use super::*;

    /// Not an untagged enum: that one answers a typo in the table with "data did not match any
    /// variant of untagged enum Raw", where the table's own error names the key (18.2).
    struct Raw<T>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de> + Default> serde::de::Visitor<'de> for Raw<T> {
        type Value = Option<T>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("true, false or a table of the layer's settings")
        }

        fn visit_bool<E: serde::de::Error>(self, on: bool) -> Result<Self::Value, E> {
            Ok(on.then(T::default))
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Some)
        }
    }

    fn de<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(
        d: D,
    ) -> Result<Option<T>, D::Error> {
        d.deserialize_any(Raw(std::marker::PhantomData))
    }

    pub(crate) fn de_on<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(
        d: D,
    ) -> Result<Option<T>, D::Error> {
        de(d)
    }

    pub(crate) fn de_off<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(
        d: D,
    ) -> Result<Option<T>, D::Error> {
        de(d)
    }

    /// A layer that is on by default: `false` when off.
    pub(crate) fn ser_on<S: Serializer, T: Serialize>(
        v: &Option<T>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match v {
            Some(t) => t.serialize(s),
            None => s.serialize_bool(false),
        }
    }

    /// A layer that is off by default (only serialized when on).
    pub(crate) fn ser_off<S: Serializer, T: Serialize>(
        v: &Option<T>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match v {
            Some(t) => t.serialize(s),
            None => s.serialize_bool(false),
        }
    }

    pub(crate) fn some_default<T: Default>() -> Option<T> {
        Some(T::default())
    }

    pub(crate) fn is_some_default<T: Default + PartialEq>(v: &Option<T>) -> bool {
        v.as_ref().is_some_and(|t| *t == T::default())
    }
}

fn invalid(msg: impl Into<String>) -> OprobeError {
    OprobeError::new(ErrorCode::UsageInvalidArgument, msg)
}

impl OperatorSpec {
    /// The default operator of a service URL.
    pub fn from_url(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            options: BTreeMap::new(),
            layers: Layers::default(),
            read: ReadOptions::default(),
            write: WriteOptions::default(),
            list: ListOptions::default(),
            http: HttpOptions::default(),
        }
    }

    /// Parse an `op.toml` document (validated).
    pub fn parse(toml_text: &str) -> Result<Self, OprobeError> {
        let s: Self = toml::from_str(toml_text).map_err(|e| {
            let mut o = OprobeError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "invalid operator: {}",
                    crate::errors::toml_error(toml_text, e.message(), e.span())
                ),
            );
            o.hint = crate::errors::closest_field(e.message());
            o
        })?;
        s.validate()?;
        Ok(s)
    }

    /// Load an operator file (`op.toml`).
    pub(crate) fn load(path: &Path) -> Result<Self, OprobeError> {
        let raw = std::fs::read_to_string(path).map_err(|e| {
            invalid(format!(
                "cannot read operator file `{}`: {e}",
                path.display()
            ))
        })?;
        let mut s = Self::parse(&raw).map_err(|e| {
            let mut o = OprobeError::new(e.code, format!("`{}`: {}", path.display(), e.message));
            o.hint = e.hint;
            o
        })?;
        if let Some(ca) = &s.http.ca_cert
            && ca.is_relative()
        {
            let dir = path
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let base = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
            s.http.ca_cert = Some(base.join(ca));
        }
        Ok(s)
    }

    /// This operator with `http.ca_cert` as the operator file `operator_ref` gives it: a
    /// relative path stays relative (what a result stores and shows), where [`Self::load`]
    /// made it absolute for this machine. Unchanged for a URL, a configured name, or a path
    /// that is not the file's.
    pub(crate) fn as_given(&self, operator_ref: &str) -> Self {
        let mut s = self.clone();
        let Some(path) = resolve::operator_file_path(operator_ref) else {
            return s;
        };
        let given = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| toml::from_str::<Self>(&raw).ok())
            .and_then(|o| o.http.ca_cert);
        if let (Some(given), Some(abs)) = (given, &self.http.ca_cert)
            && given.is_relative()
            && abs.ends_with(&given)
        {
            s.http.ca_cert = Some(given);
        }
        s
    }

    /// The `op.toml` form (defaults left out).
    pub(crate) fn to_toml(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }

    /// Check every value (the service options are checked when the operator is built).
    pub(crate) fn validate(&self) -> Result<(), OprobeError> {
        if self.url.trim().is_empty() {
            return Err(invalid("the operator has no `url`"));
        }
        let l = &self.layers;
        // W10 (11.0): a service with no HTTP client has nothing these paths change; a proof
        // of one measures noise.
        if NO_HTTP_SCHEMES.contains(&self.scheme().as_str()) {
            let http = &self.http;
            let set = http.version != HttpVersion::Auto
                || !http.keep_alive
                || http.proxy.is_some()
                || http.ca_cert.is_some()
                || http.insecure
                || l.concurrent_limit
                    .as_ref()
                    .is_some_and(|c| c.http.is_some());
            if set {
                return Err(invalid(format!(
                    "`{}` has no HTTP client: `http.*` and `layers.concurrent_limit.http` change nothing on it",
                    self.scheme()
                ))
                .with_hint("limit its operations with layers.concurrent_limit.operations"));
            }
        }
        if let Some(c) = &l.concurrent_limit {
            if c.http.is_none() && c.operations.is_none() {
                return Err(invalid(
                    "layers.concurrent_limit needs `http` or `operations` (e.g. { http = 24 })",
                ));
            }
            if c.http == Some(0) || c.operations == Some(0) {
                return Err(invalid("layers.concurrent_limit limits must be at least 1"));
            }
        }
        if let Some(r) = &l.retry {
            if !(r.factor.is_finite() && r.factor >= 1.0) {
                return Err(invalid("layers.retry.factor must be >= 1"));
            }
            if r.min_delay > r.max_delay {
                return Err(invalid(
                    "layers.retry.min_delay must not exceed layers.retry.max_delay",
                ));
            }
        }
        if let Some(t) = &l.timeout
            && (t.op.get().is_zero() || t.io.get().is_zero())
        {
            return Err(invalid("layers.timeout durations must be > 0"));
        }
        if let Some(t) = &l.tail_cut {
            // OpenDAL's builder panics outside these ranges.
            if !(50..=99).contains(&t.percentile) {
                return Err(invalid("layers.tail_cut.percentile must be within 50..99"));
            }
            if !(t.safety_factor.is_finite() && (1.0..=5.0).contains(&t.safety_factor)) {
                return Err(invalid("layers.tail_cut.safety_factor must be within 1..5"));
            }
            if t.window.get().is_zero() || t.window.get() > Duration::from_secs(120) {
                return Err(invalid("layers.tail_cut.window must be within 1ms..120s"));
            }
            if t.max_deadline
                .is_some_and(|m| m.get().is_zero() || m.get() < t.min_deadline.get())
            {
                return Err(invalid(
                    "layers.tail_cut.max_deadline must be > 0 and not below min_deadline",
                ));
            }
        }
        if let Some(a) = &l.aimd {
            // OpenDAL's builder refuses these (`AimdLayerBuilder::build`).
            let positive = |v: f64| v.is_finite() && v > 0.0;
            if !positive(a.min_rate) || !positive(a.max_rate) || a.min_rate > a.max_rate {
                return Err(invalid(
                    "layers.aimd rates must be > 0, with min_rate not above max_rate",
                ));
            }
            if !positive(a.additive_increment) {
                return Err(invalid("layers.aimd.additive_increment must be > 0"));
            }
            if a.burst == 0 {
                return Err(invalid("layers.aimd.burst must be at least 1"));
            }
        }
        if let Some(t) = &l.throttle {
            let ok = |b: ByteSize| b.0 > 0 && b.0 <= u64::from(u32::MAX);
            if !ok(t.bandwidth) || !ok(t.burst) {
                return Err(invalid(
                    "layers.throttle bandwidth and burst must be within 1B..4GiB",
                ));
            }
            // OpenDAL's ThrottleLayer refuses a write larger than the burst outright
            // (`RateLimited`: "burst size is smaller than the request size"); it does not
            // wait for it. With `write.chunk` every write of that size is known in advance
            // (K2-1: `burst = 1` failed every write of a run that then read "client_bound").
            if let Some(chunk) = self.write.chunk
                && t.burst < chunk
            {
                return Err(invalid(format!(
                    "layers.throttle.burst ({}) is below write.chunk ({chunk}): ThrottleLayer refuses every write larger than the burst",
                    t.burst
                ))
                .with_hint(format!(
                    "set layers.throttle.burst to at least {chunk}, the largest single write"
                )));
            }
        }
        if let Some(c) = &l.cache
            && c.memory.0 == 0
        {
            return Err(invalid("layers.cache.memory must be > 0"));
        }
        for (what, v) in [
            ("read.concurrent", self.read.concurrent),
            ("write.concurrent", self.write.concurrent),
            ("list.limit", self.list.limit),
        ] {
            if v == Some(0) {
                return Err(invalid(format!("{what} must be at least 1")));
            }
        }
        for (what, v) in [
            ("read.chunk", self.read.chunk),
            ("write.chunk", self.write.chunk),
        ] {
            if v.is_some_and(|c| c.0 < 4096) {
                return Err(invalid(format!("{what} must be at least 4KiB")));
            }
        }
        Ok(())
    }

    /// Change one value: `layers.retry.max_times=5`, `read.gap=1MiB`, `layers.cache=off`,
    /// `options.region=eu-west-1`; `none` removes an optional value. Validated.
    pub fn set(&mut self, path: &str, value: &str) -> Result<(), OprobeError> {
        self.apply_edits(&[(path.to_owned(), value.to_owned())])
    }

    /// Apply a set of `PATH=VALUE` edits (`--set`, `prove --with`, the app's edits) as one
    /// change, validated once at the end: the order they are given in does not matter
    /// ([`normalize_edits`]), so `layers.concurrent_limit=on` with
    /// `layers.concurrent_limit.http=24` works either way round.
    pub fn apply_edits(&mut self, edits: &[(String, String)]) -> Result<(), OprobeError> {
        let edits = normalize_edits(edits);
        let mut next = self.clone();
        for (k, v) in &edits {
            next.set_unchecked(k, v)?;
        }
        next.validate().map_err(|e| {
            let given: Vec<String> = edits.iter().map(|(k, v)| redacted_edit(k, v)).collect();
            let mut o = OprobeError::new(
                e.code,
                format!("--set {}: {}", given.join(" --set "), e.message),
            );
            o.hint = e.hint;
            o
        })?;
        *self = next;
        Ok(())
    }

    /// Start from what the application of a trace runs: what its `Config::declare` says (every
    /// layer it does not name is off) and how the layer's own client was set. Returns what of
    /// the declaration cannot be used; `None` when there is none to use.
    pub(crate) fn apply_declared(
        &mut self,
        service: &crate::trace::ServiceRecord,
    ) -> Option<Vec<String>> {
        if let Some(v) = service.http_version {
            self.http.version = v;
        }
        if let Some(on) = service.keep_alive {
            self.http.keep_alive = on;
        }
        let names = |layer: &str| {
            let path = format!("layers.{layer}");
            let of = |p: &str| p == path || p.starts_with(&format!("{path}."));
            service.declared.iter().any(|(p, _)| of(p))
        };
        let mut edits: Vec<(String, String)> = Vec::new();
        if let Some(n) = service.max_inflight_count
            && !names("concurrent_limit")
        {
            edits.push(("layers.concurrent_limit.http".into(), n.to_string()));
        }
        if service.declared.is_empty() {
            let _ = self.apply_edits(&edits);
            return None;
        }
        for layer in ["retry", "timeout"] {
            if !names(layer) {
                edits.push((format!("layers.{layer}"), "off".into()));
            }
        }
        let (good, bad): (Vec<_>, Vec<_>) = service.declared.iter().cloned().partition(|(p, v)| {
            let ours = ["layers.", "read.", "write."]
                .iter()
                .any(|t| p.starts_with(t));
            ours && Self::check_edit(p, v).is_ok()
        });
        let mut unused: Vec<String> = bad.into_iter().map(|(p, _)| p).collect();
        let paths: Vec<String> = good.iter().map(|(p, _)| p.clone()).collect();
        edits.extend(good);
        if self.apply_edits(&edits).is_err() {
            unused.extend(paths);
        }
        Some(unused)
    }

    /// Check one edit on its own (its path, its value's type and range), before it is applied
    /// with others: a layer switched on is not required to be complete yet, since the field it
    /// needs (`layers.concurrent_limit` needs `http`) may come in the same set.
    pub fn check_edit(path: &str, value: &str) -> Result<(), OprobeError> {
        // An HTTP service: every path is known on it.
        let mut scratch = Self::from_url("s3://scratch");
        let toggle_on = path
            .trim()
            .strip_prefix("layers.")
            .is_some_and(|n| !n.contains('.'))
            && !is_layer_off(value);
        if toggle_on {
            scratch.set_unchecked(path, value)
        } else {
            scratch.set(path, value)
        }
    }

    /// One edit without validating the result (a step of [`Self::apply_edits`]).
    fn set_unchecked(&mut self, path: &str, value: &str) -> Result<(), OprobeError> {
        let path = path.trim();
        let value = value.trim();
        let mut doc = toml::Value::try_from(&*self)
            .map_err(|e| OprobeError::new(ErrorCode::Internal, e.to_string()))?;
        let parts: Vec<&str> = path.split('.').collect();
        let known = parts[0] == "options" && parts.len() == 2 && !parts[1].is_empty()
            || path == "url"
            || fields::field(path).is_some();
        if !known {
            let hint = match crate::input::suggest(path, fields::set_paths()) {
                Some(s) => format!("did you mean `{s}`?"),
                None => "paths: url, options.KEY, layers.NAME[.FIELD], read.*, write.*, http.*"
                    .to_owned(),
            };
            return Err(invalid(format!("unknown operator path `{path}`")).with_hint(hint));
        }
        let layer_toggle = parts.len() == 2 && parts[0] == "layers";
        let parsed = if parts[0] == "options" {
            option_value(value).map(|v| toml::Value::String(v.to_owned()))
        } else if path == "url" {
            Some(toml::Value::String(value.to_owned()))
        } else if path == "http.proxy" {
            // `none` is a value here (no proxy, whatever HTTPS_PROXY says); `unset` or
            // `default` go back to the environment's proxy.
            match value.to_ascii_lowercase().as_str() {
                "unset" | "default" | "" => None,
                "none" | "off" => Some(toml::Value::String("none".to_owned())),
                _ => Some(toml::Value::String(value.to_owned())),
            }
        } else if path == "http.ca_cert" {
            match value.to_ascii_lowercase().as_str() {
                "none" | "unset" | "default" | "" => None,
                _ => Some(toml::Value::String(value.to_owned())),
            }
        } else {
            scalar(value, layer_toggle)
        };
        // Walk to the parent table, creating tables (a layer that was off or default).
        let root = doc.as_table_mut().expect("a spec is a table");
        let mut table = root;
        for key in &parts[..parts.len() - 1] {
            let entry = table
                .entry((*key).to_owned())
                .or_insert_with(|| toml::Value::Table(Default::default()));
            if !entry.is_table() {
                // `layers.cache = false` (or the default `true`) before setting a field.
                *entry = toml::Value::Table(Default::default());
            }
            table = entry.as_table_mut().expect("table");
        }
        let last = parts[parts.len() - 1].to_owned();
        // A layer switched on that is already on keeps its parameters.
        let keep = layer_toggle
            && parsed == Some(toml::Value::Boolean(true))
            && table.get(&last).is_some_and(toml::Value::is_table);
        match parsed {
            _ if keep => {}
            Some(v) => {
                table.insert(last, v);
            }
            None => {
                table.remove(&last);
            }
        }
        let next: Self = doc.try_into().map_err(|e: toml::de::Error| {
            let why = e.message();
            let why = if why.contains("untagged enum") {
                "not a value of this field's type"
            } else {
                why
            };
            invalid(format!("invalid value `{value}` for {path}: {why}")).with_hint(
                "counts and percentiles are numbers, sizes like 8MiB, durations like 50ms, \
                 switches on/off; a layer itself is on or off",
            )
        })?;
        *self = next;
        Ok(())
    }

    /// The service scheme of the URL (`s3`, `lab`, …).
    pub(crate) fn scheme(&self) -> String {
        self.url
            .split_once("://")
            .map(|(s, _)| s.to_ascii_lowercase())
            .unwrap_or_default()
    }

    /// The URL without secrets.
    pub(crate) fn display_url(&self) -> String {
        crate::util::redact_url(&self.url)
    }

    /// A copy whose secret options, URL credentials, proxy credentials and `ca_cert_pem` are
    /// redacted while preserving `${ENV}` references (stored in reports, proves and run files).
    pub fn redacted(&self) -> Self {
        crate::model::spec::redact_operator(self)
    }

    /// The warm-up this operator's layers need before they act ([`TAIL_CUT_WARMUP`] with
    /// `layers.tail_cut`), if any.
    pub(crate) fn layer_warmup(&self) -> Option<std::time::Duration> {
        self.layers.tail_cut.is_some().then_some(TAIL_CUT_WARMUP)
    }

    /// `read.concurrent` as OpenDAL applies it (1 when unset).
    pub(crate) fn read_concurrent(&self) -> usize {
        self.read.concurrent.unwrap_or(1).max(1)
    }

    /// `write.concurrent` as OpenDAL applies it (1 when unset).
    pub(crate) fn write_concurrent(&self) -> usize {
        self.write.concurrent.unwrap_or(1).max(1)
    }

    /// The operation timeout (`layers.timeout.op`; OpenDAL's 60 s default without the layer).
    pub(crate) fn op_timeout(&self) -> Duration {
        self.layers
            .timeout
            .as_ref()
            .map_or(Duration::from_secs(60), |t| t.op.get())
    }

    /// The longest a call that `TimeoutLayer` and `TailCutLayer` both time can last. OpenDAL's
    /// `TimeoutLayer` gives `stat`-like calls `op` and every read, write, list and delete call
    /// `io`; `TailCutLayer` has one deadline rule for all of them, so the timeout that bounds
    /// every one is the shorter of the two (60 s, OpenDAL's default, without the layer).
    pub(crate) fn call_timeout(&self) -> Duration {
        self.layers
            .timeout
            .as_ref()
            .map_or(Duration::from_secs(60), |t| t.op.get().min(t.io.get()))
    }

    /// Retries of a failed request (0 without the retry layer).
    pub(crate) fn retries(&self) -> usize {
        self.layers.retry.as_ref().map_or(0, |r| r.max_times)
    }

    /// The HTTP in-flight cap (`layers.concurrent_limit.http`).
    pub(crate) fn http_limit(&self) -> Option<usize> {
        self.layers.concurrent_limit.as_ref().and_then(|c| c.http)
    }
}

/// Whether a layer switch value takes the layer out (`off`, `false`, `no`, `none`).
pub(crate) fn is_layer_off(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "off" | "false" | "no" | "none"
    )
}

/// The layer switch of a layer field (`layers.retry.jitter` → `layers.retry`).
pub(crate) fn layer_switch(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("layers.")?;
    let (name, field) = rest.split_once('.')?;
    (!field.is_empty()).then(|| &path[..7 + name.len()])
}

/// A set of `PATH=VALUE` edits in the order they apply, the same for every front end:
/// - the last value given for a path wins;
/// - the fields of a layer switched off in the same set are dropped (the layer is out);
/// - layer switches (`layers.NAME=on|off`) and every other path apply before layer fields, so
///   a field lands in a layer switched on in the same set; otherwise the given order is kept.
pub fn normalize_edits(edits: &[(String, String)]) -> Vec<(String, String)> {
    let mut last: Vec<(String, String)> = Vec::new();
    for (k, v) in edits {
        let (k, v) = (k.trim(), v.trim());
        last.retain(|(x, _)| x != k);
        last.push((k.to_owned(), v.to_owned()));
    }
    let off = |layer: &str| last.iter().any(|(k, v)| k == layer && is_layer_off(v));
    let mut out: Vec<(String, String)> = last
        .iter()
        .filter(|(k, _)| layer_switch(k).is_none_or(|l| !off(l)))
        .cloned()
        .collect();
    out.sort_by_key(|(k, _)| layer_switch(k).is_some());
    out
}

/// `PATH=VALUE` for display: the value of a secret option (`options.secret_access_key`)
/// redacted, a URL without credentials.
pub(crate) fn redacted_edit(path: &str, value: &str) -> String {
    match path.strip_prefix("options.") {
        Some(k) if crate::util::is_secret_key(k) => format!("{path}=<redacted>"),
        Some(_) => format!("{path}={}", crate::util::strip_url_credentials(value)),
        None if path == "url" || path == "http.proxy" => {
            format!("{path}={}", crate::util::redact_url(value))
        }
        None => format!("{path}={value}"),
    }
}

/// The value `--set options.KEY=VALUE` gives the option: `None` for `none` or `unset`, which
/// remove it (11.1 set the string `"none"`, contrary to the documentation).
fn option_value(v: &str) -> Option<&str> {
    match v.to_ascii_lowercase().as_str() {
        "none" | "unset" => None,
        _ => Some(v),
    }
}

/// A `--set` value as TOML: booleans (`on`/`off` too), integers, floats, else a string;
/// `None` for `none`/`unset` (remove). For a layer key, `off`/`on` are `false`/`true`.
fn scalar(v: &str, layer_toggle: bool) -> Option<toml::Value> {
    let l = v.to_ascii_lowercase();
    match l.as_str() {
        "none" | "unset" | "default" if !layer_toggle => return None,
        "true" | "on" | "yes" => return Some(toml::Value::Boolean(true)),
        "false" | "off" | "no" | "none" => return Some(toml::Value::Boolean(false)),
        _ => {}
    }
    if let Ok(i) = v.parse::<i64>() {
        return Some(toml::Value::Integer(i));
    }
    if let Ok(f) = v.parse::<f64>()
        && f.is_finite()
    {
        return Some(toml::Value::Float(f));
    }
    Some(toml::Value::String(v.to_owned()))
}

fn to_edit_value(v: toml::Value) -> toml_edit::Value {
    match v {
        toml::Value::Boolean(b) => toml_edit::Value::from(b),
        toml::Value::Integer(i) => toml_edit::Value::from(i),
        toml::Value::Float(f) => toml_edit::Value::from(f),
        toml::Value::String(s) => toml_edit::Value::from(s),
        other => toml_edit::Value::from(other.to_string()),
    }
}

/// Apply `PATH=VALUE` `edits` in place to a [`toml_edit::Table`] representing an operator
/// (`op.toml` root or `[operators.NAME]` in `config.toml`), preserving comments, whitespace,
/// key ordering and unedited fields.
pub(crate) fn patch_toml_table(
    root: &mut toml_edit::Table,
    edits: &[(String, String)],
) -> Result<(), OprobeError> {
    let normalized = normalize_edits(edits);
    for (path, value) in &normalized {
        OperatorSpec::check_edit(path, value)?;
        let parts: Vec<&str> = path.split('.').collect();
        let layer_toggle = parts.len() == 2 && parts[0] == "layers";
        let parsed: Option<toml_edit::Value> = if parts[0] == "options" {
            option_value(value).map(toml_edit::Value::from)
        } else if path == "url" {
            Some(toml_edit::Value::from(value.as_str()))
        } else if path == "http.proxy" {
            match value.to_ascii_lowercase().as_str() {
                "unset" | "default" | "" => None,
                "none" | "off" => Some(toml_edit::Value::from("none")),
                _ => Some(toml_edit::Value::from(value.as_str())),
            }
        } else if path == "http.ca_cert" {
            match value.to_ascii_lowercase().as_str() {
                "none" | "unset" | "default" | "" => None,
                _ => Some(toml_edit::Value::from(value.as_str())),
            }
        } else {
            scalar(value, layer_toggle).map(to_edit_value)
        };

        if parts.len() == 1 {
            match parsed {
                Some(v) => {
                    root["url"] = toml_edit::Item::Value(v);
                }
                None => {
                    root.remove("url");
                }
            }
            continue;
        }

        let sec_key = parts[0];
        if !root.contains_key(sec_key)
            || (!root[sec_key].is_table() && !root[sec_key].is_inline_table())
        {
            if parsed.is_none() {
                continue;
            }
            root.insert(sec_key, toml_edit::Item::Table(toml_edit::Table::new()));
        }

        if parts.len() == 2 {
            let last = parts[1];
            let keep = layer_toggle
                && parsed.as_ref().and_then(|v| v.as_bool()) == Some(true)
                && match &root[sec_key] {
                    toml_edit::Item::Table(t) => t
                        .get(last)
                        .is_some_and(|i| i.is_table() || i.is_inline_table()),
                    toml_edit::Item::Value(toml_edit::Value::InlineTable(it)) => {
                        it.get(last).is_some_and(|v| v.as_inline_table().is_some())
                    }
                    _ => false,
                };
            if keep {
                continue;
            }
            match (&mut root[sec_key], parsed) {
                (toml_edit::Item::Table(t), Some(v)) => {
                    t[last] = toml_edit::Item::Value(v);
                }
                (toml_edit::Item::Table(t), None) => {
                    t.remove(last);
                }
                (toml_edit::Item::Value(toml_edit::Value::InlineTable(it)), Some(v)) => {
                    it.insert(last, v);
                    it.fmt();
                }
                (toml_edit::Item::Value(toml_edit::Value::InlineTable(it)), None) => {
                    it.remove(last);
                    it.fmt();
                }
                _ => {}
            }
            continue;
        }

        // `parts.len() == 3`: `layers.<layer>.<field>`
        let (layer_name, field) = (parts[1], parts[2]);
        if let toml_edit::Item::Value(toml_edit::Value::InlineTable(it)) = &root[sec_key] {
            // Promote inline `[layers]` if needed so layer sub-entries edit cleanly.
            let mut tbl = it.clone().into_table();
            tbl.set_implicit(false);
            root[sec_key] = toml_edit::Item::Table(tbl);
        }
        let Some(layers_tbl) = root[sec_key].as_table_mut() else {
            continue;
        };
        match layers_tbl.get_mut(layer_name) {
            Some(toml_edit::Item::Table(t)) => match parsed {
                Some(v) => {
                    t[field] = toml_edit::Item::Value(v);
                }
                None => {
                    t.remove(field);
                }
            },
            Some(toml_edit::Item::Value(toml_edit::Value::InlineTable(it))) => match parsed {
                Some(v) => {
                    it.insert(field, v);
                    it.fmt();
                }
                None => {
                    it.remove(field);
                    it.fmt();
                }
            },
            _ => {
                if let Some(v) = parsed {
                    let mut it = toml_edit::InlineTable::new();
                    it.insert(field, v);
                    it.fmt();
                    layers_tbl[layer_name] =
                        toml_edit::Item::Value(toml_edit::Value::InlineTable(it));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A typo in a layer's table is answered with the key and the closest one (18.2: "data did
    /// not match any variant of untagged enum Raw").
    #[test]
    fn a_typo_in_a_layer_table_names_the_closest_key() {
        let parse = |t: &str| OperatorSpec::parse(&format!("url = \"s3://b/x\"\n[layers]\n{t}\n"));
        let e = parse("retry = { max_time = 4 }").unwrap_err();
        assert!(e.message.contains("unknown field `max_time`"), "{e:?}");
        assert_eq!(e.hint.as_deref(), Some("did you mean `max_times`?"));
        let e = parse("retry = 4").unwrap_err();
        assert!(e.message.contains("true, false or a table"), "{e:?}");
        // The three spellings still read.
        assert!(parse("retry = false").unwrap().layers.retry.is_none());
        assert!(parse("tail_cut = true").unwrap().layers.tail_cut.is_some());
        let s = parse("retry = { max_times = 4 }").unwrap();
        assert_eq!(s.layers.retry.unwrap().max_times, 4);
    }

    /// W10 (11.0): a service with no HTTP client refuses the HTTP paths: 10.1 planned
    /// `--with http.version=h1` on `memory://` without complaint and once "proved" a cap of
    /// `layers.concurrent_limit.http` there (+12.8 %, from noise).
    #[test]
    fn a_service_without_http_refuses_the_http_paths() {
        for url in ["memory://", "fs:///tmp/x"] {
            let mut op = OperatorSpec::from_url(url);
            for (k, v) in [
                ("http.version", "h1"),
                ("http.keep_alive", "false"),
                ("layers.concurrent_limit.http", "4"),
            ] {
                let e = op.clone().set(k, v).unwrap_err();
                assert!(e.message.contains("no HTTP"), "{url} {k}: {}", e.message);
            }
            // Its operation limit is its own.
            op.set("layers.concurrent_limit.operations", "4").unwrap();
        }
        // The paths themselves are still known (checked against an HTTP service).
        OperatorSpec::check_edit("http.version", "h1").unwrap();
        let mut s3 = OperatorSpec::from_url("s3://b/p");
        s3.set("http.version", "h1").unwrap();
    }

    const FULL: &str = r#"
url = "s3://bucket/prefix"
[options]
region = "eu-west-1"
[layers]
concurrent_limit = { http = 24 }
retry = { max_times = 3, jitter = true, min_delay = "50ms", max_delay = "5s" }
timeout = { op = "30s", io = "10s" }
tail_cut = { percentile = 95 }
throttle = { bandwidth = "100MiB", burst = "16MiB" }
cache = { memory = "256MiB" }
[read]
chunk = "8MiB"
concurrent = 4
gap = "64KiB"
[write]
chunk = "8MiB"
concurrent = 4
[http]
version = "auto"
keep_alive = true
"#;

    #[test]
    fn a_retry_factor_is_written_as_typed() {
        let mut op = OperatorSpec::from_url("memory://");
        op.set("layers.retry.factor", "1.1").unwrap();
        let toml = op.to_toml();
        assert!(
            toml.contains("factor = 1.1") && !toml.contains("1.1000"),
            "{toml}"
        );
    }

    #[test]
    fn the_contract_example_parses_and_round_trips() {
        let s = OperatorSpec::parse(FULL).unwrap();
        assert_eq!(s.options["region"], "eu-west-1");
        assert_eq!(s.http_limit(), Some(24));
        let r = s.layers.retry.as_ref().unwrap();
        assert!(r.jitter);
        assert_eq!(r.min_delay.get(), Duration::from_millis(50));
        assert_eq!(
            s.layers.timeout.as_ref().unwrap().op.get(),
            Duration::from_secs(30)
        );
        assert_eq!(s.layers.tail_cut.as_ref().unwrap().percentile, 95);
        assert_eq!(s.layers.cache.as_ref().unwrap().memory, ByteSize::mib(256));
        assert_eq!(s.read.gap, Some(ByteSize::kib(64)));
        assert_eq!(s.write_concurrent(), 4);
        let back = OperatorSpec::parse(&s.to_toml()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn defaults_are_opendal_plus_retry_and_timeout() {
        let s = OperatorSpec::parse(r#"url = "memory://""#).unwrap();
        assert_eq!(s, OperatorSpec::from_url("memory://"));
        assert_eq!(s.retries(), 3);
        assert!(s.layers.timeout.is_some());
        assert!(s.layers.cache.is_none() && s.layers.tail_cut.is_none());
        assert_eq!(s.read_concurrent(), 1);
        // Defaults are not written back.
        assert_eq!(s.to_toml().trim(), r#"url = "memory://""#);
        // Default-on layers are written as `false` when off.
        let mut off = s.clone();
        off.layers.retry = None;
        assert!(off.to_toml().contains("retry = false"), "{}", off.to_toml());
        assert_eq!(OperatorSpec::parse(&off.to_toml()).unwrap(), off);
        let on =
            OperatorSpec::parse("url = \"memory://\"\n[layers]\ntail_cut = true\nretry = false\n")
                .unwrap();
        assert_eq!(on.layers.tail_cut, Some(TailCut::default()));
        assert!(on.layers.retry.is_none());
    }

    #[test]
    fn none_removes_an_option() {
        let mut s = OperatorSpec::from_url("s3://b/x");
        s.set("options.region", "auto").unwrap();
        s.set("options.region", "none").unwrap();
        assert!(!s.options.contains_key("region"), "{:?}", s.options);
        s.set("options.endpoint", "http://x").unwrap();
        s.set("options.endpoint", "unset").unwrap();
        assert!(s.options.is_empty(), "{:?}", s.options);
        // The same in a file `--save` patches.
        let mut doc: toml_edit::DocumentMut =
            "url = \"s3://b/x\"\n\n[options]\nregion = \"auto\"\n"
                .parse()
                .unwrap();
        patch_toml_table(
            doc.as_table_mut(),
            &[("options.region".to_owned(), "none".to_owned())],
        )
        .unwrap();
        assert!(!doc.to_string().contains("region"), "{doc}");
    }

    /// S1 (11.1 review): a TOML error never quotes a secret's value: `toml`'s `Display` prints
    /// the offending line, so an unquoted key or a number landed on stderr and in `-o json`.
    #[test]
    fn a_parse_error_never_quotes_a_secret() {
        for (src, secret) in [
            (
                "url = \"s3://b/x\"\n[options]\naccount_key = abc+/==\n",
                "abc+/==",
            ),
            (
                "url = \"s3://b/x\"\n[options]\npassword = 123456\n",
                "123456",
            ),
            (
                "url = \"s3://b/x\"\noptions = { secret_access_key = 987654 }\n",
                "987654",
            ),
        ] {
            let e = OperatorSpec::parse(src).unwrap_err();
            assert!(!e.message.contains(secret), "{src:?}: {}", e.message);
            assert!(
                e.message.contains("line 3") || e.message.contains("line 2"),
                "{}",
                e.message
            );
        }
        // Not a secret: the message says what is wrong, and where.
        let e =
            OperatorSpec::parse("url = \"s3://b/x\"\n[read]\nconcurrent = \"many\"\n").unwrap_err();
        assert!(e.message.contains("line 3"), "{}", e.message);
        assert!(!e.message.contains('|'), "no source excerpt: {}", e.message);
    }

    #[test]
    fn set_changes_one_value() {
        let mut s = OperatorSpec::from_url("s3://b/x");
        s.set("layers.retry.max_times", "5").unwrap();
        assert_eq!(s.retries(), 5);
        assert_eq!(
            s.layers.retry.as_ref().unwrap().max_delay,
            HumanDuration::secs(60)
        );
        s.set("read.gap", "1MiB").unwrap();
        assert_eq!(s.read.gap, Some(ByteSize::mib(1)));
        s.set("layers.cache.memory", "1GiB").unwrap();
        assert_eq!(s.layers.cache.as_ref().unwrap().memory.0, 1 << 30);
        s.set("layers.cache", "off").unwrap();
        assert!(s.layers.cache.is_none());
        s.set("layers.tail_cut", "on").unwrap();
        assert!(s.layers.tail_cut.is_some());
        s.set("layers.concurrent_limit.http", "24").unwrap();
        assert_eq!(s.http_limit(), Some(24));
        s.set("layers.retry.jitter", "true").unwrap();
        s.set("http.version", "h2").unwrap();
        assert_eq!(s.http.version, HttpVersion::H2);
        s.set("options.region", "auto").unwrap();
        assert_eq!(s.options["region"], "auto");
        s.set("read.gap", "none").unwrap();
        assert!(s.read.gap.is_none());
        s.set("layers.retry", "off").unwrap();
        assert_eq!(s.retries(), 0);
        // `http.proxy=none` means no proxy (not the environment's); `unset` restores it.
        s.set("http.proxy", "none").unwrap();
        assert_eq!(s.http.proxy.as_deref(), Some("none"));
        assert_eq!(
            crate::engine::operator::proxy_setting(&s.target_spec()),
            Some(None),
            "the transport bypasses HTTPS_PROXY"
        );
        assert!(s.to_toml().contains("proxy = \"none\""), "{}", s.to_toml());
        s.set("http.proxy", "http://p:3128").unwrap();
        assert_eq!(s.http.proxy.as_deref(), Some("http://p:3128"));
        s.set("http.proxy", "unset").unwrap();
        assert_eq!(s.http.proxy, None);
        assert_eq!(
            crate::engine::operator::proxy_setting(&s.target_spec()),
            None
        );
        for (p, v) in [
            ("layers.retry.max_tims", "5"),
            ("read.concurrent", "0"),
            ("read.chunk", "1"),
            ("layers.retry.max_times", "lots"),
            ("layers.tail_cut.percentile", "100"),
            ("http.version", "h3"),
        ] {
            let e = s.clone().set(p, v).unwrap_err();
            assert_eq!(e.code, ErrorCode::UsageInvalidArgument, "{p}={v}: {e:?}");
        }
        let e = s.set("layers.retry.max_tims", "5").unwrap_err();
        assert!(e.hint.unwrap().contains("layers.retry.max_times"));
    }

    #[test]
    fn edits_apply_in_any_order() {
        let e = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let want = {
            let mut s = OperatorSpec::from_url("s3://b/x");
            s.set("layers.concurrent_limit.http", "24").unwrap();
            s
        };
        for edits in [
            e(&[
                ("layers.concurrent_limit", "on"),
                ("layers.concurrent_limit.http", "24"),
            ]),
            e(&[
                ("layers.concurrent_limit.http", "24"),
                ("layers.concurrent_limit", "on"),
            ]),
        ] {
            let mut s = OperatorSpec::from_url("s3://b/x");
            s.apply_edits(&edits).unwrap();
            assert_eq!(s, want, "{edits:?}");
        }
        // Switching on a layer that is already on keeps its parameters.
        let mut s = want.clone();
        s.set("layers.concurrent_limit", "on").unwrap();
        assert_eq!(s, want);
        // The fields of a layer switched off are dropped; the last value wins.
        let mut s = OperatorSpec::from_url("s3://b/x");
        s.apply_edits(&e(&[
            ("layers.retry.max_times", "9"),
            ("layers.retry", "off"),
            ("read.gap", "1MiB"),
            ("read.gap", "2MiB"),
        ]))
        .unwrap();
        assert!(s.layers.retry.is_none());
        assert_eq!(s.read.gap, Some(ByteSize::mib(2)));
        // A layer switched on without a needed parameter still fails, once, at the end.
        let err = OperatorSpec::from_url("s3://b/x")
            .apply_edits(&e(&[("layers.concurrent_limit", "on")]))
            .unwrap_err();
        assert!(err.message.contains("needs `http`"), "{err:?}");
        // Secrets never show in the error.
        let err = OperatorSpec::from_url("s3://b/x")
            .apply_edits(&e(&[
                ("options.secret_access_key", "SEKRIT"),
                ("layers.concurrent_limit", "on"),
            ]))
            .unwrap_err();
        assert!(!err.message.contains("SEKRIT"), "{err:?}");
    }

    #[test]
    fn invalid_specs_are_refused() {
        for bad in [
            "",
            "url = \"\"",
            "url = \"s3://b\"\nbogus = 1",
            "url = \"s3://b\"\n[layers]\nconcurrent_limit = {}",
            "url = \"s3://b\"\n[layers]\nretry = { factor = 0.5 }",
            "url = \"s3://b\"\n[layers]\nthrottle = { bandwidth = 0 }",
        ] {
            assert!(OperatorSpec::parse(bad).is_err(), "{bad}");
        }
    }

    /// K2-1: `layers.throttle.burst=1` made OpenDAL refuse every write (`rate_limited`), and
    /// the run read "client_bound". Where the largest write is known (`write.chunk`), a burst
    /// below it is refused, with what to set.
    #[test]
    fn a_throttle_burst_below_the_write_chunk_is_refused() {
        let mut s = OperatorSpec::from_url("memory://");
        s.set("write.chunk", "8MiB").unwrap();
        let e = s
            .apply_edits(&[
                ("layers.throttle".to_owned(), "on".to_owned()),
                ("layers.throttle.burst".to_owned(), "1MiB".to_owned()),
            ])
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::UsageInvalidArgument);
        assert!(
            e.message
                .contains("layers.throttle.burst (1MiB) is below write.chunk (8MiB)"),
            "{}",
            e.message
        );
        assert_eq!(
            e.hint.as_deref(),
            Some("set layers.throttle.burst to at least 8MiB, the largest single write")
        );
        // In either order, and from a file.
        let mut t = OperatorSpec::from_url("memory://");
        t.set("layers.throttle.burst", "1MiB").unwrap();
        assert!(t.set("write.chunk", "8MiB").is_err());
        assert!(
            OperatorSpec::parse(
                "url = \"memory://\"\n[layers]\nthrottle = { burst = \"1MiB\" }\n[write]\nchunk = \"8MiB\"\n"
            )
            .is_err()
        );
        // At least the chunk: fine. Without `write.chunk` the largest write is the
        // application's to know.
        s.set("layers.throttle.burst", "8MiB").unwrap();
        OperatorSpec::check_edit("layers.throttle.burst", "1KiB").unwrap();
    }
}
