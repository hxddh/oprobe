//! Raw trace records produced by instrumentation (one per backend request).

use serde::{Deserialize, Serialize};

/// Storage API classification of a single backend request. Derived from the real HTTP
/// request line (S3 / GCS / Azure / OSS / COS / B2 conventions) or the OpenDAL call for
/// in-process backends.
///
/// Serialized as the API's name (`GetObject`, `UploadPart`, …): the same string a request row
/// carries in `api`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub enum Api {
    #[default]
    GetObject,
    HeadObject,
    PutObject,
    CreateMultipart,
    UploadPart,
    CompleteMultipart,
    AbortMultipart,
    ListObjects,
    DeleteObject,
    DeleteObjects,
    CopyObject,
    /// Auth/token/control-plane calls (e.g. B2 authorize, a signer's credential refresh).
    Control,
    Other,
}

impl Serialize for Api {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.label())
    }
}

impl<'de> Deserialize<'de> for Api {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<'de, str>::deserialize(d)?;
        Ok(Api::from_label(&s))
    }
}

#[cfg(feature = "schemars")]
impl schemars::JsonSchema for Api {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Api".into()
    }
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "description": "Storage API name, e.g. GetObject (OpenDAL ServiceOperation)"
        })
    }
}

impl Api {
    pub const ALL: [Api; 13] = [
        Api::GetObject,
        Api::HeadObject,
        Api::PutObject,
        Api::CreateMultipart,
        Api::UploadPart,
        Api::CompleteMultipart,
        Api::AbortMultipart,
        Api::ListObjects,
        Api::DeleteObject,
        Api::DeleteObjects,
        Api::CopyObject,
        Api::Control,
        Api::Other,
    ];

    /// Inverse of [`Api::label`] (also accepts provider `ServiceOperation` names); unknown
    /// names are [`Api::Other`].
    pub fn from_label(s: &str) -> Api {
        Api::ALL
            .iter()
            .copied()
            .find(|a| a.label() == s)
            .unwrap_or_else(|| Api::from_service_operation(s))
    }

    pub fn label(&self) -> &'static str {
        match self {
            Api::GetObject => "GetObject",
            Api::HeadObject => "HeadObject",
            Api::PutObject => "PutObject",
            Api::CreateMultipart => "CreateMultipartUpload",
            Api::UploadPart => "UploadPart",
            Api::CompleteMultipart => "CompleteMultipartUpload",
            Api::AbortMultipart => "AbortMultipartUpload",
            Api::ListObjects => "ListObjects",
            Api::DeleteObject => "DeleteObject",
            Api::DeleteObjects => "DeleteObjects",
            Api::CopyObject => "CopyObject",
            Api::Control => "Control",
            Api::Other => "Other",
        }
    }

    /// The API class of an OpenDAL `ServiceOperation` name (the exact backend API a service
    /// attached to its request), across providers: S3 `ListObjectsV2`, Azure `ListBlobs` and
    /// B2 `ListFileNames` are all [`Api::ListObjects`]. Unknown names are [`Api::Other`].
    /// The API of one HTTP request: the name the service attached (OpenDAL `ServiceOperation`)
    /// when it is known, else the URL heuristic. Services label a metadata read with the same
    /// name as a download (GCS: `GetObject` for `GET …/o/key` without `alt=media`, and for HEAD),
    /// so a `GetObject` the request itself shows to be metadata is reported as `HeadObject`.
    /// Returns the class and the exact name to record.
    pub fn resolve(
        service_op: Option<&'static str>,
        method: &http::Method,
        path: &str,
        query: Option<&str>,
    ) -> (Api, Option<&'static str>) {
        let heuristic = || classify_http(method, path, query);
        match service_op.map(|n| (n, Api::from_service_operation(n))) {
            Some((_, Api::GetObject)) if heuristic() == Api::HeadObject => {
                (Api::HeadObject, Some("HeadObject"))
            }
            Some((name, a)) if a != Api::Other => (a, Some(name)),
            _ => (heuristic(), service_op),
        }
    }

    pub fn from_service_operation(name: &str) -> Api {
        match name {
            "GetObject" | "Get" | "GetBlob" | "DownloadFileByName" | "PresignedGetObject" => {
                Api::GetObject
            }
            "HeadObject" | "Head" | "GetBlobProperties" | "GetFileInfo" | "StatObject" => {
                Api::HeadObject
            }
            "PutObject"
            | "Put"
            | "PutBlob"
            | "InsertObject"
            | "UploadFile"
            | "AppendObject"
            | "AppendBlock"
            | "Mkcol"
            | "Proppatch"
            | "ConditionalPutObject" => Api::PutObject,
            "CreateMultipartUpload"
            | "InitiateMultipartUpload"
            | "InitiateResumableUpload"
            | "StartLargeFile" => Api::CreateMultipart,
            "UploadPart"
            | "PutBlock"
            | "UploadResumableChunk"
            | "UploadPartCopy"
            | "PutBlockFromUrl" => Api::UploadPart,
            "CompleteMultipartUpload" | "PutBlockList" | "FinishLargeFile" => {
                Api::CompleteMultipart
            }
            "AbortMultipartUpload" | "CancelResumableUpload" | "CancelLargeFile" => {
                Api::AbortMultipart
            }
            "ListObjects" | "ListObjectsV2" | "ListObjectVersions" | "ListBlobs"
            | "ListFileNames" | "ListFileVersions" => Api::ListObjects,
            "DeleteObject" | "Delete" | "DeleteBlob" | "HideFile" | "DeleteFileVersion" => {
                Api::DeleteObject
            }
            "DeleteObjects"
            | "BatchDeleteObjects"
            | "BatchDeleteBlobs"
            | "DeleteMultipleObjects" => Api::DeleteObjects,
            "CopyObject" | "Copy" | "CopyBlob" | "CopyFile" | "RewriteObject" | "Move"
            // Whole objects joined into one: a copy by the service, no multipart upload's end.
            | "ComposeObject" => {
                Api::CopyObject
            }
            "AuthorizeAccount"
            | "GetUploadUrl"
            | "GetUploadPartUrl"
            | "GetDownloadAuthorization"
            | "Test" => Api::Control,
            _ => Api::Other,
        }
    }

}

/// Transport protocol a request travelled over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub enum Protocol {
    #[default]
    Http1,
    Http2,
    /// memory / fs: no network.
    InProcess,
}

/// Sequential, non-overlapping phases of one backend request in microseconds.
/// `total_us == queue + dns + tcp + proxy + tls + send + ttfb + body + stall` (±rounding).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct RequestTiming {
    /// Waiting for an in-flight request permit or a usable pooled connection.
    pub queue_us: u64,
    /// DNS resolution (only for requests that dialed a fresh connection).
    pub dns_us: u64,
    /// TCP handshake (fresh connections only).
    pub tcp_us: u64,
    /// HTTP CONNECT through an egress proxy (fresh connections only).
    pub proxy_us: u64,
    /// TLS handshake incl. ALPN (fresh connections only).
    pub tls_us: u64,
    /// Writing the request (headers + body) until the last byte left the client.
    pub send_us: u64,
    /// Request fully sent -> response headers received (server think time + 1 RTT).
    pub ttfb_us: u64,
    /// Response body transfer time while the client was waiting on the network.
    pub body_us: u64,
    /// Time the response body sat idle because the *consumer* had not polled it yet.
    pub stall_us: u64,
    pub total_us: u64,
}

impl RequestTiming {
    pub fn connect_us(&self) -> u64 {
        self.dns_us + self.tcp_us + self.proxy_us + self.tls_us
    }
}

/// The OpenDAL service a request was issued to, as OpenDAL's own metrics label it
/// (`opendal-layer-otelmetrics`): one [`crate::TraceLayer`] may be applied to several
/// operators, and an [`crate::Exporter`] tells their requests apart by this.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct ServiceLabels {
    /// The OpenDAL scheme (`s3`, `gcs`, …).
    pub scheme: std::sync::Arc<str>,
    /// The service's name: the bucket or container.
    pub namespace: std::sync::Arc<str>,
    /// The operator's root.
    pub root: std::sync::Arc<str>,
}

/// One backend request (HTTP request or in-process backend call).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct RequestRecord {
    /// The OpenDAL operation that issued the request (`read`, `write`, `stat`, …), when the
    /// service attached it.
    #[serde(skip)]
    pub operation: Option<&'static str>,
    pub api: Api,
    pub method: String,
    /// HTTP status; 0 when the request failed before a response (network error).
    pub status: u16,
    pub protocol: Protocol,
    /// Whether the request reused a pooled (warm) connection.
    pub reused: bool,
    pub conn_id: u64,
    /// Offset from the start of the owning logical operation.
    pub start_offset_us: u64,
    pub timing: RequestTiming,
    pub bytes_up: u64,
    pub bytes_down: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Remote address of the connection (the proxy's when tunnelling), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schemars", schemars(with = "Option<String>"))]
    pub remote: Option<std::net::SocketAddr>,
    /// The host and port the request was addressed to (the URL's, whatever proxy carried it):
    /// OpenTelemetry's `server.address` and `server.port`. Absent for in-process backends.
    #[serde(skip)]
    pub server: Option<(std::sync::Arc<str>, u16)>,
    /// The exact backend API (OpenDAL `ServiceOperation`) when the service attached one; the
    /// request row's `api`. `api` above is its class (aggregation).
    #[serde(skip)]
    pub service_op: Option<&'static str>,
    /// The service of the operator that issued the request, for an [`crate::Exporter`]: set
    /// on HTTP requests when the layer has one.
    #[serde(skip)]
    pub service: Option<std::sync::Arc<ServiceLabels>>,
    /// TLS handshake of the connection, on the request that dialed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<Box<crate::rows::TlsRow>>,
    /// Kernel TCP statistics of the connection at request end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp: Option<Box<crate::rows::TcpRow>>,
    /// Server signals, kernel upload timing, HTTP/2 stream waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Box<crate::rows::ReqDetail>>,
}

impl RequestRecord {
    /// A credential request of the service's signer (ECS, IMDS, STS, OAuth tokens), sent through
    /// the operator's transport: [`Api::Control`], and no OpenDAL call names it.
    pub(crate) fn is_signer(&self) -> bool {
        self.api == Api::Control && self.service_op.is_none() && self.operation.is_none()
    }

    /// Remove URL credentials from the error text
    /// ([`crate::util::strip_url_credentials`]). Every record passes here as it is captured
    /// (`OpScope::push_request`, `Recorder::record_unscoped_request`), whatever transport or
    /// backend wrote the text, so no exporter, snapshot or file sees a signature or token.
    pub(crate) fn redact(&mut self) {
        if let Some(clean) = self.error.as_deref().and_then(crate::util::redacted) {
            self.error = Some(clean);
        }
    }

    /// Clean a request that belongs to no operation: its credentials removed, and every URL's
    /// path and every error-context path hidden, as for an operation's (9.10 T3: only the
    /// credentials were).
    pub(crate) fn clean_unscoped(&mut self) {
        if let Some(err) = self.error.as_mut() {
            *err = unscoped_error(err);
        }
    }

    /// Hide the operation's keys in the error text: each of `keys` (the paths its operation
    /// named: `rename`'s and `copy`'s two, every path of a batch delete) is replaced by its
    /// hashed form ([`crate::observe::private_key`]):
    /// - as given;
    /// - inside any URL, whatever its encoding (OpenDAL's, GCS's `%2F`, a host transport's):
    ///   a URL naming a key is decoded first; and the path of every URL, and its query values
    ///   that name keys, are hashed whether a key is known or not (9.9 K1: a scope knows 64);
    /// - and every `path`, `from`, `to` or `source` of OpenDAL's error context is hashed,
    ///   known or not (9.8: only one path per operation was hidden, so `rename`'s `from`, a
    ///   copy's source and a batch delete's other paths reached the file, and a URL key quoted
    ///   unlike `hide_key`'s quoting was kept).
    ///
    /// A key shorter than 4 bytes is not searched for in free text, where it would match
    /// inside ordinary words; in a context value it is hashed all the same.
    pub(crate) fn hide_keys(&mut self, keys: &[String]) {
        if let Some(err) = self.error.as_mut() {
            *err = without_keys(err, keys);
        }
    }

    pub fn is_throttle(&self) -> bool {
        crate::rows::FailureCode::is_throttle_response(
            self.status,
            self.detail.as_deref().and_then(|d| d.error_code.as_deref()),
        )
    }
    pub fn is_error(&self) -> bool {
        self.status == 0 || self.status >= 400 || self.error.is_some()
    }
}

/// Classify an HTTP request into a storage API from method, path and query.
pub fn classify_http(method: &http::Method, path: &str, query: Option<&str>) -> Api {
    use http::Method;
    // Runs once per backend request: no allocation unless the path has upper-case letters.
    let q = query.unwrap_or_default();
    let has = |k: &str| {
        q.split('&')
            .any(|p| p.split_once('=').map_or(p, |(name, _)| name) == k)
    };
    let path_l: std::borrow::Cow<'_, str> = if path.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(path.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(path)
    };

    // Backblaze B2 native API.
    if path_l.contains("/b2api/") {
        return if path_l.contains("b2_authorize_account")
            || path_l.contains("b2_get_upload_url")
            || path_l.contains("b2_get_upload_part_url")
        {
            Api::Control
        } else if path_l.contains("b2_list_file") {
            Api::ListObjects
        } else if path_l.contains("b2_upload_part") {
            Api::UploadPart
        } else if path_l.contains("b2_start_large_file") {
            Api::CreateMultipart
        } else if path_l.contains("b2_finish_large_file") {
            Api::CompleteMultipart
        } else if path_l.contains("b2_cancel_large_file") {
            Api::AbortMultipart
        } else if path_l.contains("b2_upload_file") {
            Api::PutObject
        } else if path_l.contains("b2_delete_file") || path_l.contains("b2_hide_file") {
            Api::DeleteObject
        } else if path_l.contains("b2_copy_file") {
            Api::CopyObject
        } else if path_l.contains("b2_get_file_info") {
            Api::HeadObject
        } else {
            Api::Other
        };
    }

    // Google Cloud Storage JSON API. Batch requests (OpenDAL batches deletes) go to
    // `/batch/storage/v1`, outside the `/storage/v1/` tree.
    if *method == Method::POST && path_l.trim_end_matches('/') == "/batch/storage/v1" {
        return Api::DeleteObjects;
    }
    if path_l.starts_with("/storage/v1/") || path_l.starts_with("/upload/storage/v1/") {
        if path_l.starts_with("/upload/") {
            // A resumable session's requests carry `upload_id`: a DELETE cancels the session
            // (9.3.2 took it for a chunk, so the run's gate counted, refused and cut the abort
            // of a stopped upload like any other request).
            return if has("upload_id") && *method == Method::DELETE {
                Api::AbortMultipart
            } else if has("upload_id") {
                Api::UploadPart
            } else if q.contains("uploadType=resumable") {
                Api::CreateMultipart
            } else {
                Api::PutObject
            };
        }
        if path_l.ends_with("/compose")
            || path_l.contains("/copyto/")
            || path_l.contains("/rewriteto/")
        {
            return Api::CopyObject;
        }
        return match *method {
            Method::DELETE => Api::DeleteObject,
            Method::GET if path_l.ends_with("/o") => Api::ListObjects,
            Method::GET if q.contains("alt=media") => Api::GetObject,
            Method::GET => Api::HeadObject,
            Method::POST | Method::PUT => Api::PutObject,
            _ => Api::Other,
        };
    }

    // Azure Blob.
    if has("comp") {
        if q.contains("comp=blocklist") {
            return Api::CompleteMultipart;
        }
        if q.contains("comp=list") {
            return Api::ListObjects;
        }
        if q.contains("comp=batch") {
            return Api::DeleteObjects;
        }
        if has("blockid") && *method == Method::PUT {
            return Api::UploadPart;
        }
    }

    // S3 / OSS / COS / MinIO / R2 (S3-compatible REST).
    match *method {
        Method::GET => {
            if has("list-type")
                || has("prefix")
                || has("delimiter")
                || has("continuation-token")
                || has("marker")
                || has("restype")
            {
                Api::ListObjects
            } else if has("uploadId") {
                Api::Other // ListParts
            } else if has("session") {
                // S3 Express One Zone's CreateSession (`GET /?session`): the signer's own
                // call, not a read (10.1 counted it in GetObject's latency).
                Api::Control
            } else {
                Api::GetObject
            }
        }
        Method::HEAD => Api::HeadObject,
        Method::PUT => {
            if has("partNumber") && has("uploadId") {
                Api::UploadPart
            } else {
                Api::PutObject
            }
        }
        Method::POST => {
            if has("uploads") {
                Api::CreateMultipart
            } else if has("uploadId") {
                Api::CompleteMultipart
            } else if has("delete") {
                Api::DeleteObjects
            } else {
                Api::PutObject
            }
        }
        Method::DELETE => {
            if has("uploadId") || has("upload_id") {
                Api::AbortMultipart
            } else {
                Api::DeleteObject
            }
        }
        _ => Api::Other,
    }
}

/// `text` as [`RequestRecord::hide_keys`] leaves it.
/// [`RequestRecord::clean_unscoped`] on an error text.
pub(crate) fn unscoped_error(text: &str) -> String {
    let clean = crate::util::redacted(text).unwrap_or_else(|| text.to_owned());
    without_keys(&clean, &[])
}

fn without_keys(text: &str, keys: &[String]) -> String {
    let keys: Vec<&str> = keys
        .iter()
        .map(|k| k.trim_start_matches('/'))
        .filter(|k| k.len() >= 4)
        .collect();
    let mut out = text.to_owned();
    for key in &keys {
        if out.contains(key) {
            out = out.replace(key, &crate::observe::private_key(key));
        }
    }
    out = hide_in_urls(&out, &keys);
    hide_context_paths(&out)
}

/// `text` with the path and query values of every URL hashed: a known key in place (the
/// prefix before it kept), anything else whole. A URL that names a key is written decoded,
/// whatever its encoding. 9.9 K1: only URLs naming a known key were hidden, and a scope knows
/// at most 64, so a batch delete's 65th path reached the file in its request's URL.
fn hide_in_urls(text: &str, keys: &[&str]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let next_url = |s: &str| match (s.find("http://"), s.find("https://")) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    while let Some(i) = next_url(rest) {
        out.push_str(&rest[..i]);
        let url = &rest[i..];
        // A `'` ends a URL that one opened, before what no key goes on with; elsewhere it is the
        // key's (OpenDAL does not encode it): `payroll/O'Brien.csv` was hashed up to it only.
        let quoted = out.ends_with('\'');
        let closes = |i: usize| {
            quoted
                && !url[i + 1..]
                    .starts_with(|c: char| c.is_alphanumeric() || "%/-_.~'?&=".contains(c))
        };
        let end = url
            .char_indices()
            .find(|&(i, c)| {
                c.is_whitespace() || matches!(c, ',' | '}' | '"') || (c == '\'' && closes(i))
            })
            .map(|(i, _)| i)
            .unwrap_or(url.len());
        let (token, tail) = url.split_at(end);
        // Split before decoding: a key's `%3F` or `%26` is the key's, not the query's (9.10 T4).
        let (base, query) = token.split_once('?').unwrap_or((token, ""));
        let known = |raw: &str| {
            let mut d = crate::util::percent_decoded(raw).unwrap_or_else(|| raw.to_owned());
            for k in keys {
                if d.contains(k) {
                    d = d.replace(k, &crate::observe::private_key(k));
                }
            }
            d
        };
        let query: Vec<(String, Option<String>)> = query
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| match p.split_once('=') {
                Some((k, v)) => (k.to_owned(), Some(known(v))),
                None => (p.to_owned(), None),
            })
            .collect();
        out.push_str(&hashed_url(&known(base), &query));
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// The query parameters that carry a key or a prefix (S3, GCS, Azure listings and uploads).
const KEY_PARAMS: [&str; 13] = [
    "prefix",
    "name",
    "start-after",
    "marker",
    "key",
    "path",
    "startOffset",
    "endOffset",
    "object",
    // A listing's cursor encodes the last key it returned (GCS's base64, S3's opaque token).
    "pageToken",
    "continuation-token",
    "continuationToken",
    // S3's version and multipart-upload listings resume after a key.
    "key-marker",
];

/// `base` (a URL without its query, decoded) with its path, and each query value of `query`
/// (decoded) that names a key, hashed unless they already are.
fn hashed_url(base: &str, query: &[(String, Option<String>)]) -> String {
    let after_scheme = base.find("://").map_or(0, |i| i + 3);
    let (origin, path) = match base[after_scheme..].find('/').map(|i| i + after_scheme) {
        Some(slash) => base.split_at(slash),
        None => (base, ""),
    };
    let mut out = origin.to_owned();
    let path = path.trim_start_matches('/');
    if !path.is_empty() {
        out.push('/');
        if is_hashed(path) {
            out.push_str(path);
        } else {
            out.push_str(&crate::observe::private_key(path));
        }
    }
    if !query.is_empty() {
        let pairs: Vec<String> = query
            .iter()
            .map(|(k, v)| match v {
                Some(v) if KEY_PARAMS.contains(&k.as_str()) && !v.is_empty() && !is_hashed(v) => {
                    format!("{k}={}", crate::observe::private_key(v))
                }
                Some(v) => format!("{k}={v}"),
                None => k.clone(),
            })
            .collect();
        out.push('?');
        out.push_str(&pairs.join("&"));
    }
    out
}

/// The context entries that hold an object path in an OpenDAL error.
const PATH_CONTEXT: [&str; 4] = ["path", "from", "to", "source"];

/// `text` with the value of every path entry of each OpenDAL error context
/// (`context: { service: fs, from: a/b, to: c/d }`) hashed, unless it already is.
fn hide_context_paths(text: &str) -> String {
    const OPEN: &str = "context: { ";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(OPEN) {
        out.push_str(&rest[..i + OPEN.len()]);
        let body = &rest[i + OPEN.len()..];
        let Some(close) = body.find(" }") else {
            rest = body;
            break;
        };
        // Entries are `name: value`, joined by `, `; a value holding `, ` stays whole.
        let mut entries: Vec<String> = Vec::new();
        for part in body[..close].split(", ") {
            let named = part
                .split_once(": ")
                .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
            match entries.last_mut() {
                Some(last) if !named => {
                    last.push_str(", ");
                    last.push_str(part);
                }
                _ => entries.push(part.to_owned()),
            }
        }
        let entries: Vec<String> = entries
            .into_iter()
            .map(|e| match e.split_once(": ") {
                Some((name, value))
                    if PATH_CONTEXT.contains(&name) && !value.is_empty() && !is_hashed(value) =>
                {
                    format!("{name}: {}", crate::observe::private_key(value))
                }
                _ => e,
            })
            .collect();
        out.push_str(&entries.join(", "));
        rest = &body[close..];
    }
    out.push_str(rest);
    out
}

/// Whether `value` is a key's hashed form already (`dir/#0123456789ab`).
fn is_hashed(value: &str) -> bool {
    let name = value.rsplit('/').next().unwrap_or(value);
    name.len() == 13
        && name.starts_with('#')
        && name[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::Method;

    fn hidden(text: &str, keys: &[&str]) -> String {
        without_keys(text, &keys.iter().map(|k| (*k).to_owned()).collect::<Vec<_>>())
    }

    /// A key holding `?` or `&` hides whole: the URL is split into its path and query before
    /// either is decoded (9.9 decoded first, and `q1%3Fsalaries.csv` kept `?salaries.csv` as a
    /// query, T4). A listing's cursors name the last key: hidden too.
    /// W11 (11.0): S3 Express's session call is control, not a GetObject.
    #[test]
    fn an_s3_express_session_is_control() {
        assert_eq!(classify_http(&Method::GET, "/", Some("session")), Api::Control);
        assert_eq!(classify_http(&Method::GET, "/k", Some("x-id=GetObject")), Api::GetObject);
    }

    #[test]
    fn a_key_with_query_characters_hides_whole() {
        let e = hidden("error: url: https://h/bkt/t/q1%3Fsalaries.csv: refused", &[]);
        assert!(!e.contains("salaries"), "{e}");
        let e = hidden("url: https://h/bkt?list-type=2&prefix=a%26secret-dir&max-keys=10", &[]);
        assert!(!e.contains("secret"), "{e}");
        assert!(e.contains("max-keys=10"), "{e}");
        let e = hidden(
            "url: https://h/storage/v1/b/bkt/o?pageToken=CgtzZWNyZXQtbmFtZQ%3D%3D&continuation-token=c2VjcmV0",
            &[],
        );
        assert!(!e.contains("CgtzZWNyZXQ") && !e.contains("c2VjcmV0"), "{e}");
    }

    /// A request that belongs to no operation (a cache's own fetch, a background task) has its
    /// error's URLs and paths hidden too: 9.9 only stripped credentials from it (T3).
    #[test]
    fn an_unscoped_requests_error_hides_its_keys() {
        let e = unscoped_error("error sending request for url (https://u:pw@h/bkt/tenant/secret.csv)");
        assert!(!e.contains("secret") && !e.contains("pw"), "{e}");
    }

    /// 9.8 T1: every path of OpenDAL's error context is hashed, the operation's own or not.
    #[test]
    fn every_path_of_an_error_context_is_hidden() {
        let e = hidden(
            "NotFound (permanent) at rename, context: { service: fs, from: tenant-acme/salary-src.csv, to: dst/rename-target.csv } => entity not found",
            &["dst/rename-target.csv"],
        );
        assert!(!e.contains("salary-src") && !e.contains("rename-target"), "{e}");
        assert!(e.contains("service: fs, from: tenant-acme/#"), "{e}");
        assert!(e.contains(" } => entity not found"), "{e}");
        // A value holding `, ` stays whole; one already hashed is kept as it is.
        let e = hidden(
            "at write, context: { path: a/b, c.csv, written: 3, source: dst/#0123456789ab }",
            &[],
        );
        assert!(!e.contains("b, c.csv"), "{e}");
        assert!(e.contains("written: 3, source: dst/#0123456789ab }"), "{e}");
    }

    /// 9.8 T2: a key in a URL is found whatever the encoding: OpenDAL's (which leaves `()`),
    /// GCS's (`/` as `%2F`), or none.
    /// 1.6.0 ended every URL at a `'`, and OpenDAL leaves a key's as it is.
    #[test]
    fn a_key_with_an_apostrophe_is_hidden_whole() {
        let key = ["payroll/O'Brien salary 2026.csv".to_owned()];
        for text in [
            "send: http://127.0.0.1:9/b/payroll/O'Brien%20salary%202026.csv failed",
            "url 'http://127.0.0.1:9/b/payroll/O'Brien%20salary%202026.csv' failed",
        ] {
            for known in [&key[..], &[]] {
                let out = super::without_keys(text, known);
                assert!(!out.contains("Brien") && !out.contains("salary"), "{out}");
                assert!(out.ends_with(" failed"), "{out}");
            }
        }
    }

    #[test]
    fn a_key_in_a_url_is_hidden_whatever_its_encoding() {
        let key = "reports/payroll (final).csv";
        for url in [
            "http://127.0.0.1:9/reports/payroll%20(final).csv",
            "https://storage.googleapis.com/storage/v1/b/bk/o/reports%2Fpayroll%20%28final%29.csv?alt=json",
        ] {
            let e = hidden(
                &format!("send http request: Unexpected at reqwest::send, context: {{ url: {url} }} => send"),
                &[key],
            );
            assert!(!e.contains("payroll") && !e.contains("final"), "{e}");
            assert!(e.contains("reports/#"), "{e}");
        }
        // 9.9 K1: a URL naming a key the scope does not know (past its 64) is hidden too;
        // its origin stays.
        let e = hidden(
            "context: { url: https://s3.example.com/bkt/tenant/secret-file-069.csv?x-id=DeleteObject }",
            &[key],
        );
        assert!(!e.contains("secret-file"), "{e}");
        assert!(e.contains("https://s3.example.com/bkt/#"), "{e}");
        // An endpoint without a path is left as written.
        let e = hidden("dns error for http://h:9000 => send", &[key]);
        assert!(e.contains("http://h:9000 "), "{e}");
    }

    /// The abort of an upload is told from its chunks whatever the parameter's spelling: a
    /// GCS resumable session (`upload_id`, cancelled by a DELETE) and S3's `uploadId`.
    #[test]
    fn an_upload_session_delete_is_an_abort() {
        let gcs = "/upload/storage/v1/b/bk/o";
        let q = Some("uploadType=resumable&upload_id=ADPycd");
        assert_eq!(classify_http(&Method::DELETE, gcs, q), Api::AbortMultipart);
        assert_eq!(classify_http(&Method::PUT, gcs, q), Api::UploadPart);
        assert_eq!(
            classify_http(&Method::POST, gcs, Some("uploadType=resumable&name=k")),
            Api::CreateMultipart
        );
        assert_eq!(
            classify_http(&Method::DELETE, "/bk/k", Some("upload_id=1")),
            Api::AbortMultipart
        );
        assert_eq!(
            classify_http(&Method::DELETE, "/bk/k", Some("uploadId=1")),
            Api::AbortMultipart
        );
        // Without a ServiceOperation the gate resolves it the same way.
        assert_eq!(Api::resolve(None, &Method::DELETE, gcs, q).0, Api::AbortMultipart);
    }

    /// S3 answers "reduce your request rate" with `503 SlowDown` or `503 ServiceUnavailable`:
    /// both are throttling. Only `503 InternalError` is a server error.
    #[test]
    fn a_503_service_unavailable_is_throttling() {
        use crate::rows::FailureCode;
        for code in [None, Some("SlowDown"), Some("ServiceUnavailable")] {
            assert!(FailureCode::is_throttle_response(503, code), "{code:?}");
            assert_eq!(
                FailureCode::of_request(503, code),
                Some(FailureCode::StorageThrottled),
                "{code:?}"
            );
        }
        assert!(!FailureCode::is_throttle_response(503, Some("InternalError")));
        assert_eq!(
            FailureCode::of_request(503, Some("InternalError")),
            Some(FailureCode::Internal)
        );
        assert!(FailureCode::is_throttle_response(429, None));
        assert!(!FailureCode::is_throttle_response(500, None));
    }

    #[test]
    fn classifies_s3_requests() {
        assert_eq!(classify_http(&Method::GET, "/b/k", None), Api::GetObject);
        assert_eq!(
            classify_http(&Method::GET, "/b", Some("list-type=2&prefix=a")),
            Api::ListObjects
        );
        assert_eq!(
            classify_http(&Method::POST, "/b/k", Some("uploads")),
            Api::CreateMultipart
        );
        assert_eq!(
            classify_http(&Method::PUT, "/b/k", Some("partNumber=1&uploadId=x")),
            Api::UploadPart
        );
        assert_eq!(
            classify_http(&Method::POST, "/b/k", Some("uploadId=x")),
            Api::CompleteMultipart
        );
        assert_eq!(
            classify_http(&Method::POST, "/b", Some("delete")),
            Api::DeleteObjects
        );
        assert_eq!(
            classify_http(&Method::DELETE, "/b/k", Some("uploadId=x")),
            Api::AbortMultipart
        );
        assert_eq!(classify_http(&Method::HEAD, "/b/k", None), Api::HeadObject);
    }

    #[test]
    fn classifies_gcs_and_azure_and_b2() {
        assert_eq!(
            classify_http(&Method::GET, "/storage/v1/b/bk/o/obj", Some("alt=media")),
            Api::GetObject
        );
        assert_eq!(
            classify_http(&Method::GET, "/storage/v1/b/bk/o", Some("prefix=x")),
            Api::ListObjects
        );
        assert_eq!(
            classify_http(&Method::POST, "/batch/storage/v1", None),
            Api::DeleteObjects
        );
        assert_eq!(
            classify_http(&Method::PUT, "/c/blob", Some("comp=block&blockid=AAA")),
            Api::UploadPart
        );
        assert_eq!(
            classify_http(&Method::PUT, "/c/blob", Some("comp=blocklist")),
            Api::CompleteMultipart
        );
        assert_eq!(
            classify_http(&Method::POST, "/b2api/v2/b2_list_file_names", None),
            Api::ListObjects
        );
    }

    #[test]
    fn service_operations_map_to_api_classes() {
        for (name, api) in [
            ("ListObjectsV2", Api::ListObjects),
            ("ListBlobs", Api::ListObjects),
            ("PutBlockList", Api::CompleteMultipart),
            ("ComposeObject", Api::CopyObject),
            ("InsertObject", Api::PutObject),
            ("GetBlobProperties", Api::HeadObject),
            ("BatchDeleteBlobs", Api::DeleteObjects),
            ("AuthorizeAccount", Api::Control),
            ("PresignedGetObject", Api::GetObject),
            ("Whatever", Api::Other),
        ] {
            assert_eq!(Api::from_service_operation(name), api, "{name}");
        }
        // Canonical names map onto themselves.
        for a in Api::ALL {
            if !matches!(a, Api::Control | Api::Other) {
                assert_eq!(Api::from_service_operation(a.label()), a);
            }
        }
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::{Api, classify_http};
    use http::Method;

    #[test]
    fn gcs_metadata_reads_labelled_get_object_are_head_object() {
        let meta = Api::resolve(
            Some("GetObject"),
            &Method::GET,
            "/storage/v1/b/bench/o/data%2Fobj-1.bin",
            None,
        );
        assert_eq!(
            meta,
            (Api::HeadObject, Some("HeadObject")),
            "{:?}",
            classify_http(&Method::GET, "/storage/v1/b/bench/o/x", None)
        );
        let media = Api::resolve(
            Some("GetObject"),
            &Method::GET,
            "/storage/v1/b/bench/o/data%2Fobj-1.bin",
            Some("alt=media"),
        );
        assert_eq!(media, (Api::GetObject, Some("GetObject")));
        let head = Api::resolve(Some("GetObject"), &Method::HEAD, "/bench/key", None);
        assert_eq!(head.0, Api::HeadObject);
        assert_eq!(
            Api::resolve(Some("PutBlob"), &Method::PUT, "/c/k", None),
            (Api::PutObject, Some("PutBlob"))
        );
        assert_eq!(Api::resolve(None, &Method::GET, "/b/k", None).1, None);
    }
}
