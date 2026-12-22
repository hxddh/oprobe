//! Small shared helpers: human-friendly byte sizes and durations, formatting, redaction.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub(crate) use oprobe_trace::util::{
    civil_from_days, fmt_rfc3339, strip_url_credentials, utc_time,
};
pub use oprobe_trace::util::{now_rfc3339, ratio};

/// A byte quantity that (de)serializes as a human string (`"4MiB"`, `"512KiB"`, `"1GB"`) or a number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteSize(pub u64);

impl ByteSize {
    pub const fn kib(n: u64) -> Self {
        Self(n * 1024)
    }
    pub const fn mib(n: u64) -> Self {
        Self(n * 1024 * 1024)
    }
    pub(crate) fn as_usize(self) -> usize {
        self.0 as usize
    }
}

impl FromStr for ByteSize {
    type Err = anyhow::Error;
    /// Typed: see `crate::input::size`.
    fn from_str(raw: &str) -> Result<Self> {
        Ok(crate::input::size(raw)?)
    }
}

impl fmt::Display for ByteSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let v = self.0;
        const UNITS: [(&str, u64); 4] = [
            ("TiB", 1 << 40),
            ("GiB", 1 << 30),
            ("MiB", 1 << 20),
            ("KiB", 1 << 10),
        ];
        for (name, unit) in UNITS {
            if v >= unit && v.is_multiple_of(unit) {
                return write!(f, "{}{name}", v / unit);
            }
        }
        write!(f, "{v}B")
    }
}

impl schemars::JsonSchema for ByteSize {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ByteSize".into()
    }
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "description": "A byte size: `4MiB`, `512KiB`, `1GB` (a plain number of bytes is accepted on input)."
        })
    }
}

impl Serialize for ByteSize {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ByteSize {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            N(u64),
            S(String),
        }
        match Raw::deserialize(d)? {
            Raw::N(n) => Ok(ByteSize(n)),
            Raw::S(s) => s.parse().map_err(serde::de::Error::custom),
        }
    }
}

/// A duration that (de)serializes as a human string (`"10s"`, `"500ms"`, `"2m"`) or seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct HumanDuration(pub Duration);

impl HumanDuration {
    pub fn secs(s: u64) -> Self {
        Self(Duration::from_secs(s))
    }
    pub(crate) fn get(self) -> Duration {
        self.0
    }
    pub(crate) fn is_zero(&self) -> bool {
        self.0.is_zero()
    }
}

impl FromStr for HumanDuration {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        parse_duration(s).map(Self)
    }
}

impl fmt::Display for HumanDuration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ms = self.0.as_millis();
        if ms == 0 {
            write!(f, "0s")
        } else if ms.is_multiple_of(60_000) {
            write!(f, "{}m", ms / 60_000)
        } else if ms.is_multiple_of(1000) {
            write!(f, "{}s", ms / 1000)
        } else {
            write!(f, "{ms}ms")
        }
    }
}

impl schemars::JsonSchema for HumanDuration {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "HumanDuration".into()
    }
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "description": "A duration: `10s`, `500ms`, `2m` (plain seconds are accepted on input)."
        })
    }
}

impl Serialize for HumanDuration {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for HumanDuration {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            N(f64),
            S(String),
        }
        match Raw::deserialize(d)? {
            Raw::N(n) if n >= 0.0 => Ok(Self(Duration::from_secs_f64(n))),
            Raw::N(_) => Err(serde::de::Error::custom("duration must be >= 0")),
            Raw::S(s) => s.parse().map_err(serde::de::Error::custom),
        }
    }
}

/// A map keyed by operation id. Ids are dense integers and not chosen by anyone who could
/// collide them on purpose, so a multiply spreads them well enough: a range of a big run
/// looks one up per row many times, and SipHash made that most of its cost.
pub(crate) type IdMap<V> =
    std::collections::HashMap<u64, V, std::hash::BuildHasherDefault<IdHasher>>;

/// A map keyed by strings of the run (object keys, verbs) that a range aggregates per row:
/// foldhash, not SipHash, which was most of `hot_keys`'s cost. The keys are the user's own,
/// so collisions made on purpose are not a concern.
pub(crate) type StrMap<K, V> = std::collections::HashMap<K, V, foldhash::fast::RandomState>;

#[derive(Default)]
pub(crate) struct IdHasher(u64);

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0.rotate_left(8) ^ u64::from(*b)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0 ^ n).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

/// Give the pages freed after a large read back to the system. glibc keeps what a run's
/// decode and its views freed in its per-thread arenas (a 637k-operation run held 787 MiB with
/// its model open, 462 MiB once trimmed); other allocators return it themselves.
pub fn release_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim` takes no pointers and is safe to call from any thread at any time.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// A page of the documentation as this version shipped it (`docs/concepts.md#glossary` →
/// `https://github.com/hxddh/oprobe/blob/v6.3.0/docs/concepts.md#glossary`).
pub fn docs_url(path: &str) -> String {
    format!(
        "https://github.com/hxddh/oprobe/blob/v{}/{path}",
        env!("CARGO_PKG_VERSION")
    )
}

/// The glossary of the terms a profile prints (goodput, TTFB, 95 % interval, …).
pub fn glossary_url() -> String {
    docs_url("docs/concepts.md#glossary")
}

/// Parse `"10s"`, `"500ms"`, `"1.5m"`, `"1h"`, `"250us"` or plain seconds (`"5"`); typed errors
/// from [`crate::input::duration`].
pub fn parse_duration(raw: &str) -> Result<Duration> {
    Ok(crate::input::duration(raw)?)
}

/// Format bytes in binary units with one decimal (`"12.5 MiB"`). The unit is picked by the
/// value as printed: a byte short of 1 MiB is `1.0 MiB`, not `1024.0 KiB`.
pub fn fmt_bytes(v: u64) -> String {
    let f = v as f64;
    if f >= (1024.0 - 0.05) * 1024.0 * 1024.0 {
        format!("{:.2} GiB", f / (1024.0 * 1024.0 * 1024.0))
    } else if f >= (1024.0 - 0.05) * 1024.0 {
        format!("{:.1} MiB", f / (1024.0 * 1024.0))
    } else if f >= 1024.0 {
        format!("{:.1} KiB", f / 1024.0)
    } else {
        format!("{v} B")
    }
}

/// Format a millisecond latency with adaptive precision. The unit and the decimals are picked
/// by the value as printed: 999.6 ms is `1.00s`, not `1000ms`.
pub(crate) fn fmt_ms(ms: f64) -> String {
    let a = ms.abs();
    if !ms.is_finite() {
        "-".to_owned()
    } else if a >= 999.5 {
        format!("{:.2}s", ms / 1000.0)
    } else if a >= 99.95 {
        format!("{ms:.0}ms")
    } else if a >= 9.995 {
        format!("{ms:.1}ms")
    } else {
        format!("{ms:.2}ms")
    }
}

/// A share (0–1) as a percentage with `decimals` decimals (`12.3%`). Rounding never makes a
/// share below 1 read `100%`: such a share is cut, not rounded, at one decimal at least
/// (99.6 % is `99.6%`, 99.96 % is `99.9%`), as kept rows, warm requests and hits must not
/// claim all of them.
pub(crate) fn percent(ratio: f64, decimals: usize) -> String {
    let p = ratio * 100.0;
    if !p.is_finite() {
        return "-".to_owned();
    }
    let s = format!("{p:.decimals$}");
    if p < 100.0 && s.parse::<f64>().is_ok_and(|v| v >= 100.0) {
        let d = decimals.max(1);
        let unit = 10f64.powi(d as i32);
        // 0.996 × 100 may be a hair under 99.6: the nudge keeps its digit.
        let cut = (p * unit + 1e-6).floor().min(100.0 * unit - 1.0) / unit;
        return format!("{cut:.d$}%");
    }
    format!("{s}%")
}

/// Keys whose values must never be printed or persisted.
///
/// Covers OpenDAL's credential options across services (`secret_access_key`, `account_key`,
/// `sas_token`, `session_token`, `password`, `credential`, `private_key`, webhdfs's `delegation`
/// token, ...), customer-supplied encryption keys (`server_side_encryption_customer_key`,
/// `aws_sse_customer_key_base64`, `encryption_key`, ...), KMS key ids and generally
/// any `*_key`. `access_key_id` stays redacted as before; non-secret encryption settings such as
/// `server_side_encryption = "aws:kms"` remain visible, and so do switches
/// ([`oprobe_trace::util::is_switch_key`]): `skip_signature = true` is how a public bucket is
/// read, and a stored operator or a replay command without it signs with whatever credentials
/// are around (9.2 redacted it as a signature).
pub(crate) fn is_secret_key(key: &str) -> bool {
    if oprobe_trace::util::is_switch_key(key) {
        return false;
    }
    let k = key.to_ascii_lowercase();
    let k = k.as_str();
    const NEEDLES: [&str; 16] = [
        "secret",
        "customer_key",
        "kms_key",
        "delegation",
        "password",
        "passwd",
        "token",
        "credential",
        "access_key",
        "account_key",
        "sas",
        "private_key",
        "application_key",
        "api_key",
        "apikey",
        "signature",
    ];
    NEEDLES.iter().any(|n| k.contains(n))
        || k == "key"
        || k.ends_with("_key")
        || k.ends_with("-key")
        || (k.contains("encryption") && k.contains("key"))
        || k.contains("authorization")
}

/// Query parameter names whose values must never be printed or persisted: the option names
/// of [`is_secret_key`] (an operator URL carries options as its query) and the parameters of
/// presigned and SAS URLs ([`oprobe_trace::util::is_secret_query_key`]: signatures, tokens,
/// credentials).
pub(crate) fn is_secret_query_key(key: &str) -> bool {
    is_secret_key(key) || oprobe_trace::util::is_secret_query_key(key)
}

/// A URL safe to store and to replay: its credentials removed ([`strip_url_credentials`]:
/// `user:password@`, signatures and tokens) and the query parameters named like a secret option
/// ([`is_secret_query_key`]) dropped; the other parameters stay, in order
/// (`s3://b/p?region=x&secret_access_key=y` → `s3://b/p?region=x`). Credentials are resolved
/// again (environment, profile) when the URL is used. Text without `://` only loses what
/// [`strip_url_credentials`] removes from any text.
pub(crate) fn redact_url(raw: &str) -> String {
    let s = strip_url_credentials(raw);
    let Some(q) = s.find('?') else {
        return s;
    };
    if !s[..q].contains("://") {
        return s;
    }
    let (base, rest) = s.split_at(q);
    let rest = &rest[1..];
    let (query, fragment) = match rest.find('#') {
        Some(h) => rest.split_at(h),
        None => (rest, ""),
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .filter(|p| {
            let name = url::form_urlencoded::parse(p.as_bytes())
                .next()
                .map(|(k, _)| k.into_owned())
                .unwrap_or_default();
            !is_secret_query_key(&name)
        })
        .collect();
    let mut out = base.to_owned();
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    out.push_str(fragment);
    out
}

/// A storage URL safe to print: credentials and the query string (SAS tokens, signatures)
/// removed.
pub fn display_url(raw: &str) -> String {
    let stripped = strip_url_credentials(raw);
    match stripped.find('?') {
        Some(q) => stripped[..q].to_owned(),
        None => stripped,
    }
}

/// Replace secret values with `"<redacted>"` and strip credentials embedded in URL values
/// (e.g. an `endpoint` of `http://user:pass@host`).
pub(crate) fn redact_options(
    opts: &std::collections::BTreeMap<String, String>,
) -> std::collections::BTreeMap<String, String> {
    opts.iter()
        .map(|(k, v)| {
            if is_secret_key(k) {
                (k.clone(), "<redacted>".to_owned())
            } else {
                (k.clone(), strip_url_credentials(v))
            }
        })
        .collect()
}

/// Today's day number (days since 1970-01-01, UTC).
pub(crate) fn utc_today() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        .div_euclid(86_400)
}

/// Compact UTC timestamp for object prefixes: `20261119T093000Z`.
#[cfg(test)]
pub(crate) fn compact_utc_now() -> String {
    // 2026-11-19T09:30:00Z -> 20261119T093000Z
    now_rfc3339().replace(['-', ':'], "")
}

/// Parse a compact UTC timestamp produced by [`compact_utc_now`].
pub(crate) fn parse_compact_utc(s: &str) -> Option<std::time::SystemTime> {
    if s.len() != 16 || !s.is_ascii() || &s[8..9] != "T" || &s[15..] != "Z" {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s[r].parse::<u32>().ok();
    utc_time(
        n(0..4)? as i64,
        n(4..6)?,
        n(6..8)?,
        n(9..11)?,
        n(11..13)?,
        n(13..15)?,
    )
}

/// CRC-32C (Castagnoli), hardware-accelerated where available (SSE 4.2 / ARMv8 CRC).
pub(crate) fn crc32c(data: &[u8]) -> u32 {
    ::crc32c::crc32c(data)
}

/// Continue a CRC-32C over more data (`crc` is a previous result, `0` to start).
pub(crate) fn crc32c_append(crc: u32, data: &[u8]) -> u32 {
    ::crc32c::crc32c_append(crc, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_sizes_parse_and_print() {
        assert_eq!("4MiB".parse::<ByteSize>().unwrap(), ByteSize::mib(4));
        assert_eq!("512 KiB".parse::<ByteSize>().unwrap(), ByteSize::kib(512));
        assert_eq!("1GB".parse::<ByteSize>().unwrap().0, 1_000_000_000);
        assert_eq!("65536".parse::<ByteSize>().unwrap().0, 65536);
        assert_eq!(ByteSize::mib(8).to_string(), "8MiB");
        assert_eq!(ByteSize(1000).to_string(), "1000B");
        assert!("4XB".parse::<ByteSize>().is_err());
    }

    #[test]
    fn durations_parse() {
        assert_eq!(parse_duration("10s").unwrap(), Duration::from_secs(10));
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("1.5m").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("2").unwrap(), Duration::from_secs(2));
        assert!(parse_duration("abc").is_err());
        assert_eq!(HumanDuration::secs(120).to_string(), "2m");
    }

    #[test]
    fn crc32c_matches_reference_vectors() {
        assert_eq!(crc32c(b""), 0);
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(&[0u8; 32]), 0x8A91_36AA);
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
        assert_eq!(
            crc32c_append(crc32c(&data[..333]), &data[333..]),
            crc32c(&data)
        );
    }

    #[test]
    fn rfc3339_formatting_and_calendar_math() {
        use std::time::{Duration, UNIX_EPOCH};
        assert_eq!(fmt_rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(
            fmt_rfc3339(UNIX_EPOCH + Duration::from_secs(784_111_777)),
            "1994-11-06T08:49:37Z"
        );
        assert_eq!(
            fmt_rfc3339(UNIX_EPOCH + Duration::from_secs(951_782_400)),
            "2000-02-29T00:00:00Z"
        );
        assert_eq!(
            utc_time(2000, 2, 29, 0, 0, 0),
            Some(UNIX_EPOCH + Duration::from_secs(951_782_400))
        );
        assert_eq!(utc_time(2026, 13, 1, 0, 0, 0), None);
        assert!(parse_compact_utc("2026111xT093000Z").is_none());
    }

    #[test]
    fn rounding_picks_the_unit_and_never_says_all() {
        assert_eq!(fmt_ms(999.6), "1.00s");
        assert_eq!(fmt_ms(99.96), "100ms");
        assert_eq!(fmt_ms(9.996), "10.0ms");
        assert_eq!(fmt_ms(12.34), "12.3ms");
        // Cut to what is true, never above it (12.0: 99.51 % read `99.9%`).
        assert_eq!(percent(0.996, 0), "99.6%");
        assert_eq!(percent(0.9951, 0), "99.5%");
        assert_eq!(percent(0.99999, 0), "99.9%");
        assert_eq!(percent(0.994, 0), "99%");
        assert_eq!(percent(0.9996, 1), "99.9%");
        assert_eq!(percent(0.99996, 2), "99.99%");
        assert_eq!(percent(1.0, 0), "100%");
        assert_eq!(percent(0.123, 1), "12.3%");
        assert_eq!(percent(0.0, 2), "0.00%");
        assert_eq!(fmt_bytes(1023), "1023 B");
        assert_eq!(fmt_bytes(1_048_524), "1023.9 KiB");
        assert_eq!(fmt_bytes(1_048_575), "1.0 MiB");
        assert_eq!(fmt_bytes((1 << 30) - 1), "1.00 GiB");
    }

    #[test]
    fn compact_timestamps_roundtrip() {
        let s = compact_utc_now();
        assert!(parse_compact_utc(&s).is_some(), "{s}");
    }

    #[test]
    fn secrets_are_redacted() {
        let mut m = std::collections::BTreeMap::new();
        m.insert("secret_access_key".to_owned(), "x".to_owned());
        m.insert("bucket".to_owned(), "b".to_owned());
        let r = redact_options(&m);
        assert_eq!(r["secret_access_key"], "<redacted>");
        assert_eq!(r["bucket"], "b");
    }

    #[test]
    fn secret_keys_cover_opendal_credentials_and_encryption_keys() {
        for k in [
            "secret_access_key",
            "access_key_id",
            "session_token",
            "security_token",
            "account_key",
            "sas_token",
            "password",
            "credential",
            "credential_path",
            "private_key",
            "application_key",
            "server_side_encryption_customer_key",
            "server_side_encryption_customer_key_md5",
            "server_side_encryption_aws_kms_key_id",
            "encryption_key",
            "master_key",
            "SSE_KEY",
            "key",
            "api_key",
            "aws_sse_customer_key_base64",
            "aws_sse_kms_key_id",
            "delegation",
        ] {
            assert!(is_secret_key(k), "{k} must be secret");
        }
        for k in [
            "bucket",
            "region",
            "endpoint",
            "root",
            "server_side_encryption",
            "server_side_encryption_customer_algorithm",
            "account_name",
            "container",
            "allow_anonymous",
            "enable_virtual_host_style",
            "skip_signature",
            "disable_config_load",
        ] {
            assert!(!is_secret_key(k), "{k} is not secret");
        }
    }

    /// A switch is kept wherever an operator is stored or printed: an unsigned run of a public
    /// bucket replays unsigned (9.2 dropped `skip_signature` as if it were a signature, and
    /// the replay command signed with the credentials of whoever ran it).
    #[test]
    fn switches_survive_redaction() {
        let url = "s3://bucket/p?skip_signature=true&region=us-east-1";
        assert_eq!(redact_url(url), url);
        assert_eq!(
            redact_url("s3://bucket/p?skip_signature=true&secret_access_key=hunter2"),
            "s3://bucket/p?skip_signature=true"
        );
        let options: std::collections::BTreeMap<String, String> = [
            ("skip_signature", "true"),
            ("disable_config_load", "true"),
            ("signature", "hunter2"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let shown = redact_options(&options);
        assert_eq!(shown["skip_signature"], "true");
        assert_eq!(shown["disable_config_load"], "true");
        assert_eq!(shown["signature"], "<redacted>");
    }

    /// What 9.2's redaction missed reaches no stored or printed URL: a password with a `/`
    /// (an AWS secret key), a token in the fragment, a Swift temp URL, a GCS resumable
    /// session, a percent-encoded URL in a value; and an option value that is a bare SAS
    /// token or a presigned path loses its signature.
    #[test]
    fn credentials_in_every_form_are_removed_from_stored_urls_and_options() {
        assert_eq!(
            redact_url("s3://AKIA:wJalr/XUtn+FEMI/K7MDENG@bucket/p?region=x"),
            "s3://bucket/p?region=x"
        );
        assert_eq!(
            redact_url("https://h/cb?a=1#access_token=hunter2&state=2"),
            "https://h/cb?a=1#state=2"
        );
        assert_eq!(
            redact_url("swift://c/p?temp_url_sig=hunter2&temp_url_expires=1"),
            "swift://c/p?temp_url_expires=1"
        );
        assert_eq!(
            display_url("https://storage.googleapis.com/upload/b/o?upload_id=hunter2"),
            "https://storage.googleapis.com/upload/b/o"
        );
        assert_eq!(
            redact_url("s3://b/p?endpoint=http%3A%2F%2Fak%3Ahunter2%40minio%3A9000"),
            "s3://b/p?endpoint=http%3A%2F%2Fminio%3A9000"
        );
        let options: std::collections::BTreeMap<String, String> = [
            ("endpoint", "http://ak:hun/ter2@minio:9000"),
            ("source", "/c/k?sv=2024&sig=hunter2"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let shown = redact_options(&options);
        assert_eq!(shown["endpoint"], "http://minio:9000");
        assert_eq!(shown["source"], "/c/k?sv=2024");
    }

    #[test]
    fn redacted_urls_keep_only_what_is_not_secret() {
        assert_eq!(
            redact_url("webdav://alice:hunter2@host/files"),
            "webdav://host/files"
        );
        assert_eq!(
            redact_url("s3://bucket/p?region=eu-west-1&secret_access_key=hunter2"),
            "s3://bucket/p?region=eu-west-1"
        );
        assert_eq!(
            redact_url("s3://bucket?secret_access_key=hunter2"),
            "s3://bucket"
        );
        assert_eq!(
            redact_url(
                "azblob://c/p?sv=2024&sig=hunter2&SessionToken=hunter2&X-Amz-Signature=hunter2&sas_token=hunter2&password=hunter2&endpoint=http://h#f"
            ),
            "azblob://c/p?sv=2024&endpoint=http://h#f"
        );
        // A presigned URL given as the operator: every provider's signature and token go.
        assert_eq!(
            redact_url(
                "https://h/k?X-Amz-Credential=AK&X-Amz-Security-Token=T&AWSAccessKeyId=AK&X-Goog-Signature=S&x-oss-security-token=T&q-signature=S&access_token=T&X-Amz-Expires=60"
            ),
            "https://h/k?X-Amz-Expires=60"
        );
        // Percent-encoded names are recognised.
        assert_eq!(
            redact_url("s3://b?secret%5Faccess%5Fkey=x&a=1"),
            "s3://b?a=1"
        );
        assert_eq!(redact_url("memory://"), "memory://");
        assert_eq!(redact_url("prod-bucket"), "prod-bucket");
        assert_eq!(redact_url("lab://demo?x=1"), "lab://demo?x=1");
    }

    #[test]
    fn url_credentials_are_stripped() {
        assert_eq!(
            strip_url_credentials("http://user:pa:ss@minio:9000/x?y=1"),
            "http://minio:9000/x?y=1"
        );
        assert_eq!(
            strip_url_credentials("https://host.example"),
            "https://host.example"
        );
        assert_eq!(
            strip_url_credentials("http://127.0.0.1:8080"),
            "http://127.0.0.1:8080"
        );
        assert_eq!(strip_url_credentials("no url here"), "no url here");
        assert_eq!(
            strip_url_credentials("a http://u@h b https://u:p@k/"),
            "a http://h b https://k/"
        );
        assert_eq!(
            display_url("webdav://u:p@host/dir?sig=abc"),
            "webdav://host/dir"
        );
        let mut m = std::collections::BTreeMap::new();
        m.insert("endpoint".to_owned(), "http://ak:sk@minio:9000".to_owned());
        assert_eq!(redact_options(&m)["endpoint"], "http://minio:9000");
    }
}
