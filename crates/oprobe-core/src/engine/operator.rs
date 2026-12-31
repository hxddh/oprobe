//! Building OpenDAL operators: the instrumented one under test and a plain admin one
//! (dataset seeding, verification, cleanup) that never pollutes measurements.

use std::sync::{Arc, Once};
use std::time::Duration;

use anyhow::Result;
use opendal::Operator;
use opendal::layers::{RetryLayer, TimeoutLayer};

use super::gate::Gate;
use crate::config::TargetSpec;
use crate::errors::{ErrorCode, OprobeError};
use crate::net::{FidelityTransport, TlsClientOptions, TransportConfig};
use crate::operator::{HttpOptions, OperatorSpec};
use crate::trace::layer::{InProcessObserveLayer, TraceContextLayer};
use crate::trace::{Phase, Recorder};

static REGISTRY: Once = Once::new();

fn ensure_registry() {
    REGISTRY.call_once(opendal::install_default);
}

/// The raw backend shared by every operator of a session (essential for `memory://`).
/// The cargo feature that compiles the OpenDAL service behind `scheme`, when this build
/// lacks it (`None`: compiled in, or not an optional service).
pub fn missing_service_feature(scheme: &str) -> Option<&'static str> {
    let (on, feature) = match scheme {
        "s3" => (cfg!(feature = "services-s3"), "services-s3"),
        "gcs" => (cfg!(feature = "services-gcs"), "services-gcs"),
        "azblob" => (cfg!(feature = "services-azblob"), "services-azblob"),
        "oss" => (cfg!(feature = "services-oss"), "services-oss"),
        "cos" => (cfg!(feature = "services-cos"), "services-cos"),
        "obs" => (cfg!(feature = "services-obs"), "services-obs"),
        "b2" => (cfg!(feature = "services-b2"), "services-b2"),
        "webdav" => (cfg!(feature = "services-webdav"), "services-webdav"),
        "azdls" => (cfg!(feature = "services-azdls"), "services-azdls"),
        "azfile" => (cfg!(feature = "services-azfile"), "services-azfile"),
        "swift" => (cfg!(feature = "services-swift"), "services-swift"),
        "tos" => (cfg!(feature = "services-tos"), "services-tos"),
        "webhdfs" => (cfg!(feature = "services-webhdfs"), "services-webhdfs"),
        "upyun" => (cfg!(feature = "services-upyun"), "services-upyun"),
        "http" => (cfg!(feature = "services-http"), "services-http"),
        _ => (true, ""),
    };
    (!on).then_some(feature)
}

pub fn base_operator(target: &TargetSpec) -> Result<Operator> {
    ensure_registry();
    if missing_service_feature(&target.scheme).is_some() {
        return Err(OprobeError::new(
            ErrorCode::StorageUnsupported,
            format!(
                "this oprobe was built without the `{}` service",
                target.scheme
            ),
        )
        .with_hint(
            "install a build with every service: `cargo install --locked --git \
             https://github.com/hxddh/oprobe oprobe --features all-services`",
        )
        .into());
    }
    let mut opts = target.resolved_options()?;
    opts.remove("ca_cert_pem");
    Operator::via_iter(&target.scheme, opts.clone()).map_err(|e| {
        let code = crate::errors::opendal_code(&e).unwrap_or(ErrorCode::ConfigInvalid);
        let mut err = OprobeError::new(
            code,
            format!(
                "cannot configure the `{}` backend for {}: {e}",
                target.scheme,
                target.display()
            ),
        );
        if e.kind() == opendal::ErrorKind::ConfigInvalid {
            err = err.with_hint(backend_config_hint(&target.scheme, &opts));
        } else if target.scheme == "fs" {
            // Never the storage credentials' hint that "permission denied" gets elsewhere.
            err = err.with_hint(
                "name a directory that exists, or one that the user that runs oprobe may create",
            );
        }
        anyhow::Error::new(err)
    })
}

/// What to set when OpenDAL refuses a backend configuration: the required options that are
/// really missing (the bucket or container usually comes from the URL), then where options go.
pub(crate) fn backend_config_hint(
    scheme: &str,
    opts: &std::collections::BTreeMap<String, String>,
) -> String {
    let has = |k: &str| opts.get(k).is_some_and(|v| !v.trim().is_empty());
    let mut missing: Vec<String> = crate::config::required_options(scheme)
        .iter()
        .filter(|k| !has(k))
        .map(|k| format!("`{k}`"))
        .collect();
    if scheme == "azblob"
        && !has("endpoint")
        && !has("account_name")
        && !missing.iter().any(|m| m == "`endpoint`")
    {
        missing.push("`endpoint` (https://ACCOUNT.blob.core.windows.net) or `account_name`".into());
    }
    let what = if missing.is_empty() {
        "check the backend options".to_owned()
    } else {
        format!("set {}", missing.join(" and "))
    };
    format!(
        "{what}: pass `--set options.KEY=VALUE` (or as a query of the URL), or add it under \
         [operators.NAME.options] in the config file"
    )
}

/// The directories of an `fs` target's root that do not exist yet: OpenDAL creates them when
/// it builds the operator. On drop those left empty are removed again, so a mistyped path
/// leaves nothing behind.
pub(crate) struct MadeDirs(Vec<std::path::PathBuf>);

impl MadeDirs {
    pub(crate) fn of(target: &TargetSpec) -> Self {
        let root = (target.scheme == "fs")
            .then(|| target.options.get("root"))
            .flatten();
        Self(root.map_or_else(Vec::new, |r| {
            std::path::Path::new(r)
                .ancestors()
                .take_while(|p| !p.as_os_str().is_empty() && !p.exists())
                .map(std::path::Path::to_path_buf)
                .collect()
        }))
    }
}

impl Drop for MadeDirs {
    fn drop(&mut self) {
        // Deepest first; one that holds anything (kept data, another run's) stays, and so do
        // those above it.
        for d in &self.0 {
            if std::fs::remove_dir(d).is_err() {
                return;
            }
        }
    }
}

/// Where the region of an S3 target comes from.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RegionSource {
    /// `region` option (URL, flag, target).
    Configured,
    /// `AWS_REGION` / `AWS_DEFAULT_REGION`.
    Environment,
    /// Asked the service (`x-amz-bucket-region` of a HeadBucket, or the endpoint's name).
    Detected,
    /// Nothing known: OpenDAL's default (`us-east-1`).
    Default,
}

/// The region of an S3 target and where it comes from; detects it (HeadBucket, ≤ 3 s) when
/// none is configured. `None` for other services.
pub(crate) async fn s3_region(target: &TargetSpec) -> Option<(String, RegionSource)> {
    if target.scheme != "s3" {
        return None;
    }
    if let Some(r) = target.options.get("region") {
        return Some((r.clone(), RegionSource::Configured));
    }
    for k in ["AWS_REGION", "AWS_DEFAULT_REGION"] {
        if let Ok(r) = std::env::var(k)
            && !r.is_empty()
        {
            return Some((r, RegionSource::Environment));
        }
    }
    if !target
        .options
        .get("disable_config_load")
        .is_some_and(|v| v.trim() == "true")
        && let Some(r) = aws_config_region()
    {
        return Some((r, RegionSource::Environment));
    }
    match detect_s3_region(target).await {
        Some(r) => Some((r, RegionSource::Detected)),
        None => Some(("us-east-1".into(), RegionSource::Default)),
    }
}

/// Read `region` for the active `AWS_PROFILE` (`default` when unset) from `AWS_CONFIG_FILE` or
/// `~/.aws/config`.
pub(crate) fn aws_config_region() -> Option<String> {
    let path = std::env::var_os("AWS_CONFIG_FILE")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|h| std::path::PathBuf::from(h).join(".aws/config"))
        })?;
    let text = std::fs::read_to_string(path).ok()?;
    parse_aws_config_region(
        &text,
        &std::env::var("AWS_PROFILE").unwrap_or_else(|_| "default".into()),
    )
}

pub(crate) fn parse_aws_config_region(text: &str, profile: &str) -> Option<String> {
    let profile = profile.trim();
    if profile.is_empty() {
        return None;
    }
    let mut in_section = false;
    for raw in text.lines() {
        let line = raw.split(['#', ';']).next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if let Some(sec) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let sec = sec.trim();
            let name = sec.strip_prefix("profile").map(str::trim).unwrap_or(sec);
            in_section = name == profile;
            continue;
        }
        if in_section
            && let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("region")
        {
            let v = v.trim().trim_matches(['"', '\'']).trim();
            if !v.is_empty() {
                return Some(v.to_owned());
            }
        }
    }
    None
}

/// The region the service reports for an S3 bucket (`None`: not determinable).
pub(crate) async fn detect_s3_region(target: &TargetSpec) -> Option<String> {
    let bucket = target.options.get("bucket")?.clone();
    let endpoint = target
        .options
        .get("endpoint")
        .and_then(|e| crate::config::expand_env(e).ok());
    let budget = Duration::from_secs(3);
    match endpoint.filter(|e| !e.contains("amazonaws.com")) {
        // Other S3-compatible services: OpenDAL's detection (endpoint name, then HeadBucket).
        #[cfg(feature = "services-s3")]
        Some(ep) => {
            tokio::time::timeout(budget, opendal::services::S3::detect_region(&ep, &bucket))
                .await
                .ok()
                .flatten()
        }
        #[cfg(not(feature = "services-s3"))]
        Some(_) => None,
        // AWS answers HeadBucket on the global endpoint with the bucket's region in a header,
        // whatever the status (301 / 403 included): a PermanentRedirect avoided up front.
        None => {
            let mut b = reqwest::Client::builder().timeout(budget);
            match proxy_setting(target) {
                Some(None) => b = b.no_proxy(),
                Some(Some(p)) => {
                    if let Ok(px) = reqwest::Proxy::all(&p) {
                        b = b.proxy(px);
                    }
                }
                None => {}
            }
            if target.insecure {
                b = b.danger_accept_invalid_certs(true);
            }
            if let Ok(tls) = tls_options(target)
                && let Some(pem) = &tls.extra_ca_pem
                && let Ok(certs) = reqwest::Certificate::from_pem_bundle(pem.as_bytes())
            {
                for c in certs {
                    b = b.add_root_certificate(c);
                }
            }
            let resp = b
                .build()
                .ok()?
                .head(format!("https://{bucket}.s3.amazonaws.com/"))
                .send()
                .await
                .ok()?;
            resp.headers()
                .get("x-amz-bucket-region")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        }
    }
}

/// Prepare a target before its operator is built: detect the region of an S3 bucket that has
/// none configured.
pub(crate) async fn prepare_target(target: &mut TargetSpec) -> Result<()> {
    if let Some((region, RegionSource::Detected)) = s3_region(target).await {
        target.options.insert("region".into(), region);
    }
    Ok(())
}

pub(crate) fn tls_options(target: &TargetSpec) -> Result<TlsClientOptions> {
    let extra_ca_pem = match &target.ca_cert {
        Some(p) => {
            let pem = std::fs::read_to_string(p).map_err(|e| {
                OprobeError::new(
                    ErrorCode::ConfigInvalid,
                    format!("cannot read CA certificate `{}`: {e}", p.display()),
                )
                .with_hint(
                    "check `http.ca_cert` in the operator or pass a readable PEM bundle with `--set http.ca_cert=PATH`",
                )
            })?;
            let certs = reqwest::Certificate::from_pem_bundle(pem.as_bytes()).map_err(|e| {
                OprobeError::new(
                    ErrorCode::ConfigInvalid,
                    format!("invalid CA certificate `{}`: {e}", p.display()),
                )
                .with_hint("pass a PEM-encoded CA bundle (`-----BEGIN CERTIFICATE-----`)")
            })?;
            if certs.is_empty() {
                return Err(OprobeError::new(
                    ErrorCode::ConfigInvalid,
                    format!("CA certificate `{}` contains no certificates", p.display()),
                )
                .with_hint("pass a PEM-encoded CA bundle (`-----BEGIN CERTIFICATE-----`)")
                .into());
            }
            Some(pem)
        }
        None => target.options.get("ca_cert_pem").cloned(),
    };
    Ok(TlsClientOptions {
        alpn_protocols: Vec::new(),
        extra_ca_pem,
        insecure_skip_verify: target.insecure,
    })
}

pub(crate) fn proxy_setting(target: &TargetSpec) -> Option<Option<String>> {
    match target.proxy.as_deref() {
        None => None,
        Some(p) if p.eq_ignore_ascii_case("none") || p.is_empty() => Some(None),
        Some(p) => Some(Some(p.to_owned())),
    }
}

/// The instrumented `HttpFetch`'s settings: the operator's HTTP options and the target's TLS
/// and proxy (no in-flight cap: see [`measured_operator`]).
pub fn transport_config(target: &TargetSpec, http: &HttpOptions) -> Result<TransportConfig> {
    Ok(TransportConfig {
        http: http.version,
        keep_alive: http.keep_alive,
        max_inflight: None,
        tls: tls_options(target)?,
        proxy: proxy_setting(target),
        // `OPROBE_TCP_INFO=0` turns the per-request kernel statistics off.
        tcp_info: std::env::var("OPROBE_TCP_INFO").map_or(true, |v| v != "0"),
    })
}

/// The tracing layer: OpenDAL's own HTTP client, instrumented (the fidelity transport), behind
/// the run's `gate` (budgets and cancellation) when there is one.
pub(crate) fn trace_layer(
    target: &TargetSpec,
    http: &HttpOptions,
    recorder: Option<Arc<Recorder>>,
    gate: Option<&Gate>,
) -> Result<TraceContextLayer> {
    transport_layer(target, transport_config(target, http)?, recorder, gate)
}

fn transport_layer(
    target: &TargetSpec,
    cfg: TransportConfig,
    recorder: Option<Arc<Recorder>>,
    gate: Option<&Gate>,
) -> Result<TraceContextLayer> {
    let https = target.endpoint().is_none_or(|e| e.starts_with("https"));
    // On the lab, every request outside the measured window says so.
    let mark = local_endpoint(target).then(|| recorder.clone());
    let transport = FidelityTransport::new(cfg, https, recorder)?;
    Ok(match (gate, mark) {
        (Some(g), Some(r)) => TraceContextLayer::new(g.wrap(Unmeasured(transport, r))),
        (Some(g), None) => TraceContextLayer::new(g.wrap(transport)),
        (None, Some(r)) => TraceContextLayer::new(Unmeasured(transport, r)),
        (None, None) => TraceContextLayer::new(transport),
    })
}

/// The header the run's cleaner marks its requests with, on a local endpoint only (the lab):
/// the lab spares cleanup from its faults and limits, and only cleanup. 9.3.4's lab spared
/// every delete, so a delete-heavy workload looked clean on the fault labs.
pub(crate) const CLEANUP_HEADER: &str = "x-oprobe-cleanup";

/// The header every request outside the measured window carries, on a local endpoint only
/// (the lab): an untraced transport's (the reachability and protocol probes, the preflight, the
/// dataset's upload and verification) and the measured transport's outside
/// [`Phase::Measure`] (the warmup). The lab limits them like any request, but they do not start
/// the clock of a limit that steps in time (`lab://timevarying`): it counts from the first
/// measured request, so the step falls at the same point of every run's window however long
/// the upload and the warmup's retries took (11.1).
pub(crate) const UNMEASURED_HEADER: &str = "x-oprobe-unmeasured";

/// A transport that marks every request with a header ([`CLEANUP_HEADER`]).
struct Mark<T>(T, &'static str);

impl<T: opendal::HttpTransport> opendal::HttpTransport for Mark<T> {
    async fn fetch(
        &self,
        mut req: http::Request<opendal::Buffer>,
    ) -> opendal::Result<http::Response<opendal::HttpBody>> {
        req.headers_mut()
            .insert(self.1, http::HeaderValue::from_static("1"));
        self.0.fetch(req).await
    }
}

/// A transport that marks its requests [`UNMEASURED_HEADER`] unless its recorder is measuring
/// (none: never).
struct Unmeasured<T>(T, Option<Arc<Recorder>>);

impl<T: opendal::HttpTransport> opendal::HttpTransport for Unmeasured<T> {
    async fn fetch(
        &self,
        mut req: http::Request<opendal::Buffer>,
    ) -> opendal::Result<http::Response<opendal::HttpBody>> {
        if self.1.as_ref().is_none_or(|r| r.phase() != Phase::Measure) {
            req.headers_mut()
                .insert(UNMEASURED_HEADER, http::HeaderValue::from_static("1"));
        }
        self.0.fetch(req).await
    }
}

/// Whether `target`'s endpoint is on this machine (the lab): only there are requests marked
/// (a real service never sees the headers).
fn local_endpoint(target: &TargetSpec) -> bool {
    target.endpoint().is_some_and(|e| {
        url::Url::parse(&e).ok().is_some_and(|u| match u.host() {
            Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        })
    })
}

/// [`trace_layer`] of an ungated cleaner: its requests carry [`CLEANUP_HEADER`] when the
/// endpoint is local.
fn cleaner_trace_layer(target: &TargetSpec) -> Result<TraceContextLayer> {
    if !local_endpoint(target) {
        return trace_layer(target, &HttpOptions::default(), None, None);
    }
    let cfg = transport_config(target, &HttpOptions::default())?;
    let https = target.endpoint().is_some_and(|e| e.starts_with("https"));
    let transport = FidelityTransport::new(cfg, https, None)?;
    Ok(TraceContextLayer::new(Mark(transport, CLEANUP_HEADER)))
}

/// The measured operator: the service through the instrumented `HttpTransport` (every request is
/// traced into `recorder`), wrapped in `spec`'s layers.
pub async fn measured_operator(
    base: &Operator,
    target: &TargetSpec,
    spec: &OperatorSpec,
    recorder: &Arc<Recorder>,
    tree_registry: Option<await_tree::Registry>,
) -> Result<Operator> {
    measured_operator_with(base, target, spec, recorder, tree_registry, None, None).await
}

/// [`measured_operator`] behind the run's `gate`, reusing an already-warmed
/// [`opendal::layers::TailCutLayer`] when given.
pub(crate) async fn measured_operator_with(
    base: &Operator,
    target: &TargetSpec,
    spec: &OperatorSpec,
    recorder: &Arc<Recorder>,
    tree_registry: Option<await_tree::Registry>,
    shared_tail_cut: Option<opendal::layers::TailCutLayer>,
    gate: Option<&Gate>,
) -> Result<Operator> {
    let mut op = base.clone();
    if !target.is_network() {
        // The budgets, beneath what is measured, where the HTTP gate is for other services.
        if let Some(g) = gate {
            op = op.layer(g.charge_layer());
        }
        op = op.layer(InProcessObserveLayer::new(recorder.clone()));
    }
    // `layers.concurrent_limit.http` is enforced by the instrumented transport itself, with the
    // semantics of `ConcurrentLimitLayer::with_http_concurrent_limit` (a permit per request,
    // held until its body is consumed), so the wait is measured as the request's queue stage;
    // the layer would wait outside the transport, where it cannot be attributed.
    let mut cfg = transport_config(target, &spec.http)?;
    cfg.max_inflight = spec.http_limit();
    op = op.layer(transport_layer(target, cfg, Some(recorder.clone()), gate)?);
    // Beneath every measured layer: the timers above cannot cut an abort, and a cancelled
    // run aborts the uploads that wait in a throttle or a backoff.
    if let Some(g) = gate {
        op = op.layer(g.shield_layer());
    }
    // Async call stacks: operations are registered as await-tree roots by the runner, OpenDAL
    // sub-tasks by `ScopePropagatingExecutor`, and the transports add zero-allocation spans per
    // request. OpenDAL's `AwaitTreeLayer` is not used: it wraps every call and read chunk and
    // cost ~14% throughput on small requests (examples/overhead.rs).
    let _ = tree_registry;
    recorder.set_cache_enabled(spec.layers.cache.is_some());
    let mut layers = spec.clone();
    if let Some(c) = &mut layers.layers.concurrent_limit {
        c.http = None;
        if c.operations.is_none() {
            layers.layers.concurrent_limit = None;
        }
    }
    crate::operator::build::apply_layers_with_recorder(
        op,
        &layers,
        true,
        shared_tail_cut,
        Some(recorder.clone()),
    )
    .await
}

/// Fail fast when the endpoint cannot be reached at all (connection refused, unknown host):
/// the admin operator would otherwise retry every dataset upload for minutes. One `stat` on a
/// key that does not exist, without retries; any HTTP answer (404, 403, ...) passes. The probe
/// uses the run's transport and HTTP version (a server that only speaks HTTP/2 is reachable
/// for an HTTP/2 client), behind the run's `gate`.
pub(crate) async fn check_reachable(
    base: &Operator,
    target: &TargetSpec,
    http: &HttpOptions,
    gate: Option<&Gate>,
) -> Result<()> {
    let h = HttpOptions {
        version: http.version,
        ..http.clone()
    };
    let probe = base
        .clone()
        .layer(trace_layer(target, &h, None, gate)?)
        .layer(TimeoutLayer::new().with_timeout(Duration::from_secs(20)));
    let Err(e) = probe.stat(".oprobe-reachability-check").await else {
        return Ok(());
    };
    let chain = error_chain(&e);
    let l = chain.to_ascii_lowercase();
    // Wording differs by OS: "Connection refused (os error 111)" on Linux, "(os error 61)" on
    // macOS, "No connection could be made because the target machine actively refused it.
    // (os error 10061)" on Windows.
    let unreachable = super::ops::is_connect_failure(&e)
        || [
            "connection refused",
            "actively refused",
            "os error 10061",
            "connect: ",
            "dns error",
            "failed to lookup address",
            "name or service not known",
            "no addresses to connect to",
            "nodename nor servname",
        ]
        .iter()
        .any(|n| l.contains(n));
    if unreachable {
        return Err(unreachable_error(target, &chain).into());
    }
    Ok(())
}

/// The proxy the requests to `target` go through, without its credentials, and where it is
/// set: `http.proxy`, or the environment (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, unless
/// `NO_PROXY` exempts the endpoint). `None`: they go to the endpoint directly.
fn proxy_in_use(target: &TargetSpec) -> Option<(String, &'static str)> {
    use crate::net::ProxyConfig;
    match proxy_setting(target) {
        Some(None) => None,
        Some(Some(p)) => {
            let p = ProxyConfig::parse(&p, "").ok()?;
            Some((p.display(), "`http.proxy`"))
        }
        None => {
            let endpoint = target.endpoint().and_then(|e| url::Url::parse(&e).ok());
            let https = endpoint.as_ref().is_none_or(|u| u.scheme() == "https");
            let p = ProxyConfig::from_env(https)?;
            let direct = endpoint
                .as_ref()
                .and_then(|u| u.host_str())
                .is_some_and(|h| p.bypass(h));
            (!direct).then(|| (p.display(), "the environment"))
        }
    }
}

/// An OpenDAL error and its sources on one line, each text once (OpenDAL's own message already
/// names its first source).
fn error_chain(e: &opendal::Error) -> String {
    let mut chain = e.to_string();
    let mut src = std::error::Error::source(e);
    while let Some(s) = src {
        let t = s.to_string();
        if !chain.contains(&t) {
            chain.push_str(": ");
            chain.push_str(&t);
        }
        src = s.source();
    }
    chain
}

/// `host:port` of an endpoint URL (the scheme's default port when it names none).
fn host_port(endpoint: &str) -> Option<String> {
    let u = url::Url::parse(endpoint).ok()?;
    let host = u.host_str().filter(|h| !h.is_empty())?;
    Some(match u.port_or_known_default() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    })
}

/// The error of a target that cannot be reached: one plain cause (`connection refused by
/// 127.0.0.1:9999`), the operator, and the storage library's report (`chain`) as the detail.
///
/// Behind a proxy the client only ever connects to the proxy, so the proxy is what refused,
/// could not be resolved or could not be reached: it is named, not the endpoint (9.2 said the
/// endpoint refused the connection, and hinted at `options.endpoint`).
pub(crate) fn unreachable_error(target: &TargetSpec, chain: &str) -> OprobeError {
    if let Some((proxy, set_by)) = proxy_in_use(target) {
        return proxy_unreachable_error(target, &proxy, set_by, chain);
    }
    let endpoint = target.endpoint();
    let at = endpoint
        .as_deref()
        .and_then(host_port)
        .or(endpoint)
        .unwrap_or_else(|| target.display());
    let (dns, refused) = connect_failure_kind(chain);
    let (code, cause, hint) = if dns {
        let host = at.rsplit_once(':').map_or(at.as_str(), |(h, _)| h);
        (
            ErrorCode::NetDns,
            format!("cannot resolve {host}"),
            "check the endpoint's host name (`--set options.endpoint=URL`), DNS and the proxy",
        )
    } else if refused {
        (
            ErrorCode::NetUnreachable,
            format!("connection refused by {at}"),
            "check that the service is running at that address and the endpoint is right \
             (`--set options.endpoint=URL`)",
        )
    } else {
        (
            ErrorCode::NetUnreachable,
            format!("cannot connect to {at}"),
            "check the endpoint (`--set options.endpoint=URL`), the network path and the proxy",
        )
    };
    OprobeError::new(code, format!("{cause} ({})", target.display()))
        .with_hint(hint)
        .with_detail(chain.trim())
}

/// What the storage library's report of a failed connection says: (the name could not be
/// resolved, the connection was refused).
fn connect_failure_kind(chain: &str) -> (bool, bool) {
    let l = chain.to_ascii_lowercase();
    let dns = [
        "dns error",
        "failed to lookup address",
        "name or service not known",
        "nodename nor servname",
        "no such host",
    ]
    .iter()
    .any(|n| l.contains(n));
    let refused = ["connection refused", "actively refused", "os error 10061"]
        .iter()
        .any(|n| l.contains(n));
    (dns, refused)
}

/// [`unreachable_error`] of a target whose requests go through `proxy` (set by `set_by`).
fn proxy_unreachable_error(
    target: &TargetSpec,
    proxy: &str,
    set_by: &str,
    chain: &str,
) -> OprobeError {
    let at = host_port(proxy).unwrap_or_else(|| proxy.to_owned());
    let (dns, refused) = connect_failure_kind(chain);
    let (code, cause) = if dns {
        let host = at.rsplit_once(':').map_or(at.as_str(), |(h, _)| h);
        (
            ErrorCode::NetDns,
            format!("cannot resolve the proxy {host}"),
        )
    } else if refused {
        (
            ErrorCode::NetUnreachable,
            format!("connection refused by the proxy {at}"),
        )
    } else {
        (
            ErrorCode::NetUnreachable,
            format!("cannot connect through the proxy {at}"),
        )
    };
    OprobeError::new(
        code,
        format!("{cause} ({}, proxy set by {set_by})", target.display()),
    )
    .with_hint(
        "check that the proxy is running at that address, set another with \
         `--set http.proxy=URL`, or connect directly with `--set http.proxy=none`",
    )
    .with_detail(chain.trim())
}

/// What [`credential_source`] says of a target that sends unsigned requests.
pub(crate) const UNSIGNED: &str = "unsigned requests";

/// Where the credentials of `target` come from, as far as the configuration and the
/// environment tell (`AWS_ACCESS_KEY_ID`, `~/.aws/credentials`, an operator option); `None`
/// when nothing names them (the service's metadata endpoint, or no credentials at all).
pub(crate) fn credential_source(target: &TargetSpec) -> Option<String> {
    let opt = |k: &str| target.options.get(k).is_some_and(|v| !v.trim().is_empty());
    let env = |k: &str| std::env::var(k).is_ok_and(|v| !v.trim().is_empty());
    let on = |k: &str| target.options.get(k).is_some_and(|v| v.trim() == "true");
    if on("skip_signature") || on("allow_anonymous") {
        return Some(UNSIGNED.into());
    }
    let option = |k: &str| format!("the operator's `{k}` option");
    let home = || {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(std::path::PathBuf::from)
    };
    let config_load = !on("disable_config_load");
    match target.scheme.as_str() {
        "s3" => {
            if opt("access_key_id") {
                return Some(option("access_key_id"));
            }
            if env("AWS_ACCESS_KEY_ID") {
                return Some("AWS_ACCESS_KEY_ID".into());
            }
            if !config_load {
                return None;
            }
            if env("AWS_WEB_IDENTITY_TOKEN_FILE") {
                return Some("AWS_WEB_IDENTITY_TOKEN_FILE".into());
            }
            let profile = std::env::var("AWS_PROFILE").unwrap_or_else(|_| "default".into());
            if let Ok(f) = std::env::var("AWS_SHARED_CREDENTIALS_FILE") {
                return Some(format!("{f} (profile {profile})"));
            }
            if home().is_some_and(|h| h.join(".aws/credentials").is_file()) {
                return Some(format!("~/.aws/credentials (profile {profile})"));
            }
            None
        }
        "gcs" => {
            for k in ["credential", "credential_path", "token"] {
                if opt(k) {
                    return Some(option(k));
                }
            }
            if env("GOOGLE_APPLICATION_CREDENTIALS") {
                return Some("GOOGLE_APPLICATION_CREDENTIALS".into());
            }
            if config_load
                && home().is_some_and(|h| {
                    h.join(".config/gcloud/application_default_credentials.json")
                        .is_file()
                })
            {
                return Some("gcloud's application default credentials".into());
            }
            None
        }
        "azblob" => {
            for k in ["account_key", "sas_token"] {
                if opt(k) {
                    return Some(option(k));
                }
            }
            [
                "AZURE_STORAGE_CONNECTION_STRING",
                "AZURE_STORAGE_ACCOUNT_KEY",
                "AZURE_STORAGE_SAS_TOKEN",
            ]
            .into_iter()
            .find(|k| env(k))
            .map(str::to_owned)
        }
        _ => [
            "access_key_id",
            "account_key",
            "sas_token",
            "credential",
            "password",
            "token",
        ]
        .into_iter()
        .find(|k| opt(k))
        .map(option),
    }
}

/// Where to put credentials for `scheme` (the hint of `auth.no_credentials`).
fn credentials_hint(scheme: &str) -> &'static str {
    match scheme {
        "s3" => {
            "set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY (or AWS_PROFILE), or send unsigned \
             requests to a public bucket with --set options.skip_signature=true"
        }
        "gcs" => {
            "set GOOGLE_APPLICATION_CREDENTIALS to a service account key file, or send unsigned \
             requests to a public bucket with --set options.skip_signature=true"
        }
        "azblob" => {
            "set AZURE_STORAGE_ACCOUNT_KEY (or AZURE_STORAGE_SAS_TOKEN), or send unsigned \
             requests to a public container with --set options.skip_signature=true"
        }
        _ => {
            "set credentials for the operator (OpenDAL's credential chain for the service), or \
             send unsigned requests to a public bucket with --set options.skip_signature=true"
        }
    }
}

/// A preflight failure of `target`, stated plainly: what happened, at which endpoint, with
/// which credentials (`credentials rejected by s3.eu-west-1.amazonaws.com:443 (credentials from
/// AWS_ACCESS_KEY_ID): InvalidAccessKeyId: …`); the storage library's report becomes the
/// detail. Other errors pass through unchanged.
pub(crate) fn explain_preflight(err: anyhow::Error, target: &TargetSpec) -> anyhow::Error {
    let Some(e) = err.downcast_ref::<OprobeError>() else {
        return err;
    };
    let at = target
        .endpoint()
        .map(|ep| host_port(&ep).unwrap_or(ep))
        .unwrap_or_else(|| target.display());
    let network = target.is_network();
    let creds = match credential_source(target) {
        _ if !network => String::new(),
        Some(s) if s == UNSIGNED => format!(" ({s})"),
        Some(s) => format!(" (credentials from {s})"),
        None => " (credentials from OpenDAL's default chain)".to_owned(),
    };
    let parts = crate::errors::provider_parts(&e.message, e.code);
    let call = crate::guard::refused_call(&e.message);
    // Credentials that were accepted lack one permission: which call was refused says which.
    let lacks = e.code == ErrorCode::AuthDenied
        && parts
            .as_ref()
            .is_none_or(|(what, _)| *what == "access denied");
    let to = call
        .filter(|_| lacks)
        .map(|c| format!("may not {c}: "))
        .unwrap_or_default();
    let message = match (e.code, parts) {
        (ErrorCode::AuthDenied | ErrorCode::AuthNoCredentials, Some((what, rest))) => {
            format!("{to}{what} by {at}{creds}: {rest}")
        }
        (ErrorCode::AuthDenied, None) => format!("{to}access denied by {at}{creds}"),
        (ErrorCode::AuthNoCredentials, None) => format!("no credentials found for {at}"),
        (_, Some((what, rest))) => format!("{what} at {at}: {rest}"),
        (_, None) => return err,
    };
    let hint = match (e.code, call) {
        (ErrorCode::AuthNoCredentials, _) => Some(credentials_hint(&target.scheme)),
        (ErrorCode::AuthDenied, _) if !network => {
            Some("give the user that runs oprobe read and write permission on the directory")
        }
        (ErrorCode::AuthDenied, Some(crate::guard::WRITE)) if lacks => Some(
            "allow writes under the target (oprobe writes only under oprobe-run-*/), or measure \
             the data that is there with `--existing PREFIX`, which writes nothing",
        ),
        (ErrorCode::AuthDenied, Some(crate::guard::DELETE)) if lacks => Some(
            "allow deletes under the target: oprobe removes the test data it writes (under \
             oprobe-run-*/)",
        ),
        (ErrorCode::AuthDenied, Some(crate::guard::LIST)) if lacks => Some(
            "allow listing the target (`s3:ListBucket` on S3), and check the bucket name: a \
             bucket of another account answers the same",
        ),
        _ => None,
    };
    let mut out = OprobeError::new(e.code, message).with_detail(e.message.clone());
    // Otherwise what the service answered says what to do (`analysis::hints`).
    out.hint = hint.map(str::to_owned).or_else(|| e.hint.clone());
    out.into()
}

/// With `http.version = "h2"`, check the target speaks HTTP/2 before anything else (design v5 §3, M6):
/// an endpoint without h2c (plain HTTP) or without `h2` in ALPN (TLS) would otherwise fail
/// every request of the run.
pub(crate) async fn check_protocol(
    base: &Operator,
    target: &TargetSpec,
    http: &HttpOptions,
    gate: Option<&Gate>,
) -> Result<()> {
    if http.version != crate::net::HttpVersion::H2 || !target.is_network() {
        return Ok(());
    }
    let probe = base
        .clone()
        .layer(trace_layer(target, http, None, gate)?)
        .layer(TimeoutLayer::new().with_timeout(Duration::from_secs(10)));
    let Err(e) = probe.stat(".oprobe-protocol-check").await else {
        return Ok(());
    };
    if e.kind() == opendal::ErrorKind::NotFound || e.kind() == opendal::ErrorKind::PermissionDenied
    {
        // The server answered over HTTP/2.
        return Ok(());
    }
    let chain = error_chain(&e);
    let l = chain.to_ascii_lowercase();
    let protocol = [
        "http2",
        "h2",
        "protocol",
        "preface",
        "frame",
        "alpn",
        "connection closed",
        "connection reset",
        "broken pipe",
        "unexpected eof",
        "error sending request",
    ]
    .iter()
    .any(|n| l.contains(n));
    if !protocol {
        return Ok(());
    }
    let endpoint = target.endpoint().unwrap_or_else(|| target.display());
    let plain = endpoint.starts_with("http://");
    Err(OprobeError::new(
        ErrorCode::NetHttp,
        format!(
            "{endpoint} does not speak HTTP/2{} (`http.version = \"h2\"`): {chain}",
            if plain { " with prior knowledge (h2c)" } else { " (no `h2` in ALPN)" }
        ),
    )
    .with_hint(
        "use `--set http.version=auto` or `--set http.version=h1`; lab targets speak HTTP/2 as lab://NAME?proto=h2c (plain), h2 or https (TLS)",
    )
    .into())
}

/// Untraced operator that fails fast (few retries, short timeouts): the preflight check,
/// behind the run's `gate`.
pub(crate) fn preflight_operator(
    base: &Operator,
    target: &TargetSpec,
    gate: Option<&Gate>,
) -> Result<Operator> {
    let mut op = base.clone().layer(match gate {
        Some(g) => trace_layer(target, &HttpOptions::default(), None, Some(g))?,
        // Ungated: the probe's cleaner.
        None => cleaner_trace_layer(target)?,
    });
    if let Some(g) = gate {
        op = op.layer(g.shield_layer());
        // A service without an HTTP transport has no gate in it: its calls are charged here.
        if !target.is_network() {
            op = op.layer(g.charge_layer());
        }
    }
    Ok(op
        .layer(
            TimeoutLayer::new()
                .with_timeout(Duration::from_secs(30))
                .with_io_timeout(Duration::from_secs(15)),
        )
        // A few quick retries of temporary errors (throttling); persistent ones fail at once.
        .layer(
            RetryLayer::default()
                .with_jitter()
                .with_min_delay(Duration::from_millis(200))
                .with_max_times(4)
                .with_max_delay(Duration::from_secs(2)),
        ))
}

/// Untraced, patient operator outside any gate: cleanup (deleting test data), which no budget
/// and no cancellation may stop.
pub fn admin_operator(base: &Operator, target: &TargetSpec) -> Result<Operator> {
    admin_operator_with(base, target, None)
}

/// [`admin_operator`] behind the run's `gate`: dataset preparation and verification, which
/// count against the budgets and stop when the run is cancelled.
pub(crate) fn admin_operator_with(
    base: &Operator,
    target: &TargetSpec,
    gate: Option<&Gate>,
) -> Result<Operator> {
    let mut op = base.clone().layer(match gate {
        Some(g) => trace_layer(target, &HttpOptions::default(), None, Some(g))?,
        // Ungated: the run's cleaner.
        None => cleaner_trace_layer(target)?,
    });
    if let Some(g) = gate {
        op = op.layer(g.shield_layer());
        // A service without an HTTP transport has no gate in it: its calls are charged here.
        if !target.is_network() {
            op = op.layer(g.charge_layer());
        }
    }
    Ok(op
        .layer(
            TimeoutLayer::new()
                .with_timeout(Duration::from_secs(300))
                .with_io_timeout(Duration::from_secs(60)),
        )
        .layer(
            RetryLayer::default()
                .with_jitter()
                .with_min_delay(Duration::from_millis(100))
                .with_max_times(10)
                .with_max_delay(Duration::from_secs(10)),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_made_for_a_run_go_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("a/b");
        let mut t = TargetSpec {
            scheme: "fs".into(),
            ..Default::default()
        };
        t.options.insert("root".into(), root.display().to_string());
        let made = MadeDirs::of(&t);
        std::fs::create_dir_all(&root).unwrap();
        drop(made);
        assert!(!dir.path().join("a").exists() && dir.path().exists());
        // What holds something stays.
        let made = MadeDirs::of(&t);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(dir.path().join("a/kept"), "x").unwrap();
        drop(made);
        assert!(!root.exists() && dir.path().join("a/kept").exists());
        // One that was there before is never removed.
        std::fs::create_dir(&root).unwrap();
        drop(MadeDirs::of(&t));
        assert!(root.exists());
    }

    /// A request is in flight in the lab until its response body has been sent: a second
    /// request while a slow body streams is over `max_inflight_before_503: 1`. 9.3.5 released
    /// the count with the headers, and the second request was served.
    #[tokio::test]
    async fn the_lab_counts_a_streaming_body_in_flight() {
        let faults = crate::lab::LabConfig {
            max_inflight_before_503: Some(1),
            stream_bandwidth_kib_s: Some(256),
            ..Default::default()
        };
        let lab = crate::lab::LabServer::spawn("127.0.0.1:0", faults)
            .await
            .unwrap();
        let target = lab.profile("b").operator.target().unwrap();
        let base = base_operator(&target).unwrap();
        admin_operator(&base, &target)
            .unwrap()
            .write("big", vec![7u8; 1 << 20])
            .await
            .unwrap();
        let op = base.layer(trace_layer(&target, &HttpOptions::default(), None, None).unwrap());
        // About 4 s at 256 KiB/s: the body is still streaming during the stat below.
        let reader = op.reader("big").await.unwrap();
        let mut stream = reader.into_bytes_stream(..).await.unwrap();
        use futures::StreamExt;
        assert!(stream.next().await.is_some(), "the body has started");
        let e = op.stat("big").await.unwrap_err();
        assert!(
            e.is_temporary() || e.kind() == opendal::ErrorKind::RateLimited,
            "{e}"
        );
        drop(stream);
    }

    /// The lab spares the run's cleaner, and only it: a workload's deletes meet its faults.
    /// 9.3.4's lab spared every DELETE and batch delete.
    #[tokio::test]
    async fn the_lab_spares_the_cleaner_and_faults_workload_deletes() {
        let faults = crate::lab::LabConfig {
            throttle_every_n_requests: Some(1),
            ..Default::default()
        };
        let lab = crate::lab::LabServer::spawn("127.0.0.1:0", faults)
            .await
            .unwrap();
        let target = lab.profile("b").operator.target().unwrap();
        let base = base_operator(&target).unwrap();
        let cleaner = admin_operator(&base, &target).unwrap();
        cleaner.write("k1", vec![1u8; 8]).await.unwrap();
        cleaner.write("k2", vec![1u8; 8]).await.unwrap();
        let workload = base
            .clone()
            .layer(trace_layer(&target, &HttpOptions::default(), None, None).unwrap());
        assert!(
            workload.delete("k1").await.is_err(),
            "a workload delete is throttled"
        );
        assert!(
            workload
                .delete_iter(["k1".to_owned(), "k2".to_owned()])
                .await
                .is_err(),
            "and a batch delete"
        );
        cleaner.delete("k1").await.unwrap();
        cleaner.delete_iter(["k2".to_owned()]).await.unwrap();
        assert!(
            cleaner
                .list("")
                .await
                .unwrap()
                .iter()
                .all(|e| e.path().ends_with('/'))
        );
    }

    #[test]
    fn backend_config_hints_name_flags_and_only_missing_options() {
        let mut o = std::collections::BTreeMap::new();
        o.insert("container".to_owned(), "c".to_owned());
        let h = backend_config_hint("azblob", &o);
        assert!(!h.contains("`container`"), "{h}");
        assert!(h.contains("`endpoint`"), "{h}");
        assert!(h.contains("--set options.KEY=VALUE"), "{h}");
        assert!(h.contains("[operators.NAME.options]"), "{h}");
        assert!(!h.contains("-o KEY"), "{h}");
        let h = backend_config_hint("s3", &Default::default());
        assert!(h.contains("set `bucket`"), "{h}");
        let t = TargetSpec::from_url("azblob://c/p").unwrap();
        let e = base_operator(&t).unwrap_err();
        let b = crate::errors::classify(&e, "azblob");
        assert_eq!(b.code, ErrorCode::ConfigInvalid, "{b:?}");
        let hint = b.hint.unwrap_or_default();
        assert!(!hint.contains("`container`"), "{hint}");
        assert!(hint.contains("--set options."), "{hint}");
    }

    /// An unreachable endpoint: the plain cause first, OpenDAL's report only in the detail.
    #[test]
    fn unreachable_targets_state_one_plain_cause() {
        let mut t = TargetSpec::from_url("s3://b/x").unwrap();
        t.options
            .insert("endpoint".into(), "http://127.0.0.1:9999".into());
        // Directly, whatever proxy the environment of the test names.
        t.proxy = Some("none".into());
        let dump = "Unexpected (temporary) at stat, context: { uri: http://127.0.0.1:9999/b/x, \
                    service: s3 } => send http request, source: error sending request: client \
                    error (Connect): tcp connect error: Connection refused (os error 111) ";
        let e: anyhow::Error = unreachable_error(&t, dump).into();
        let b = crate::errors::classify(&e, "s3");
        assert_eq!(b.code, ErrorCode::NetUnreachable);
        assert_eq!(b.message, "connection refused by 127.0.0.1:9999 (s3://b/x)");
        assert_eq!(b.detail.as_deref(), Some(dump.trim()));
        let hint = b.hint.unwrap();
        assert_eq!(hint, hint.trim_end(), "no trailing space: {hint:?}");
        assert!(hint.contains("--set options.endpoint="), "{hint}");
        let b = crate::errors::classify(
            &unreachable_error(&t, "dns error: failed to lookup address information").into(),
            "s3",
        );
        assert_eq!(b.code, ErrorCode::NetDns);
        assert_eq!(b.message, "cannot resolve 127.0.0.1 (s3://b/x)");
    }

    /// Behind a proxy, the proxy is what refused the connection: 9.2 named the endpoint
    /// ("connection refused by 127.0.0.1:9999") and hinted at `options.endpoint`.
    #[test]
    fn an_unreachable_proxy_is_named_not_the_endpoint() {
        let mut t = TargetSpec::from_url("s3://b/x").unwrap();
        t.options
            .insert("endpoint".into(), "http://127.0.0.1:9999".into());
        t.proxy = Some("http://user:secret@127.0.0.1:3128".into());
        let dump = "Unexpected (temporary) at stat => send http request, source: error sending \
                    request: client error (Connect): tcp connect error: Connection refused (os \
                    error 111)";
        let b = crate::errors::classify(&unreachable_error(&t, dump).into(), "s3");
        assert_eq!(b.code, ErrorCode::NetUnreachable);
        assert_eq!(
            b.message,
            "connection refused by the proxy 127.0.0.1:3128 (s3://b/x, proxy set by `http.proxy`)"
        );
        let hint = b.hint.unwrap();
        assert!(hint.contains("--set http.proxy=none"), "{hint}");
        assert!(!hint.contains("options.endpoint"), "{hint}");
        let b = crate::errors::classify(
            &unreachable_error(&t, "dns error: failed to lookup address information").into(),
            "s3",
        );
        assert_eq!(b.code, ErrorCode::NetDns);
        assert!(
            b.message.starts_with("cannot resolve the proxy 127.0.0.1 "),
            "{}",
            b.message
        );
        let b = crate::errors::classify(&unreachable_error(&t, "connect: timed out").into(), "s3");
        assert!(
            b.message
                .starts_with("cannot connect through the proxy 127.0.0.1:3128 "),
            "{}",
            b.message
        );
        // `http.proxy=none` connects directly: the endpoint is named.
        t.proxy = Some("none".into());
        let b = crate::errors::classify(&unreachable_error(&t, dump).into(), "s3");
        assert_eq!(b.message, "connection refused by 127.0.0.1:9999 (s3://b/x)");
    }

    /// A rejected key names the endpoint and where the key came from; the dump is the detail.
    #[test]
    fn auth_errors_name_the_endpoint_and_the_credential_source() {
        let mut t = TargetSpec::from_url("s3://b").unwrap();
        t.options.insert(
            "endpoint".into(),
            "https://s3.eu-west-1.amazonaws.com".into(),
        );
        t.options.insert("access_key_id".into(), "AKIA".into());
        let dump = "preflight: cannot list the target: PermissionDenied (persistent) at list => \
                    S3Error { code: \"InvalidAccessKeyId\", message: \"The AWS Access Key Id you \
                    provided does not exist in our records.\" }";
        let e = anyhow::Error::new(
            OprobeError::new(ErrorCode::AuthDenied, dump).with_hint("check the credentials"),
        );
        let b = crate::errors::classify(&explain_preflight(e, &t), "s3");
        assert_eq!(b.code, ErrorCode::AuthDenied);
        assert_eq!(
            b.message,
            "credentials rejected by s3.eu-west-1.amazonaws.com:443 (credentials from the \
             operator's `access_key_id` option): InvalidAccessKeyId: The AWS Access Key Id you \
             provided does not exist in our records."
        );
        assert_eq!(b.detail.as_deref(), Some(dump));
        // A directory has no credentials (18.2: "credentials from OpenDAL's default chain").
        let fs = TargetSpec::from_url("fs:///srv/data").unwrap();
        let e = anyhow::Error::new(OprobeError::new(
            ErrorCode::AuthDenied,
            "preflight: cannot write a test object: PermissionDenied (persistent) at write => \
             permission denied",
        ));
        let b = crate::errors::classify(&explain_preflight(e, &fs), "fs");
        assert!(
            b.message
                .starts_with("may not write a test object: access denied by"),
            "{}",
            b.message
        );
        let said = format!("{} {}", b.message, b.hint.unwrap());
        assert!(!said.contains("credential"), "{said}");
        assert!(said.contains("permission on the directory"), "{said}");
        // No credentials at all: where to put them, per service.
        let mut g = TargetSpec::from_url("gs://b").unwrap();
        g.options
            .insert("disable_config_load".into(), "true".into());
        let e = anyhow::Error::new(OprobeError::new(
            ErrorCode::AuthNoCredentials,
            "preflight: cannot list the target: ConfigInvalid => no valid credential found",
        ));
        let b = crate::errors::classify(&explain_preflight(e, &g), "gcs");
        assert_eq!(
            b.message,
            "no credentials found for storage.googleapis.com:443"
        );
        assert!(
            b.hint.unwrap().contains("GOOGLE_APPLICATION_CREDENTIALS"),
            "{:?}",
            b.detail
        );
        // Unsigned requests say so.
        g.options.insert("skip_signature".into(), "true".into());
        assert_eq!(credential_source(&g).as_deref(), Some(UNSIGNED));
    }
}
