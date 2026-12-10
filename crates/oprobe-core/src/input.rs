//! Typed parsers for every kind of user input (design v4 §8).
//!
//! One parser per input kind — durations, sizes, rates and shares, URLs and schemes, presets,
//! access patterns, pricing providers, enums, run references, `KEY=VALUE` pairs. Each returns
//! an [`OprobeError`] with a `usage.*` code and, where a near miss is likely, a "did you mean"
//! hint. The CLI (clap `value_parser`s in [`clap`]), the config and profile loaders and the MCP
//! server all call these, so one bad value gets the same code and message on every surface.
//!
//! Values that come from a file (a profile, `config.toml`) are re-coded `config.invalid` by
//! their loader; the message stays the same.

use std::time::Duration;

use crate::config::{Access, Preset};
use crate::errors::{ErrorCode, OprobeError};
use crate::util::ByteSize;

/// A typed input error: `usage.invalid_argument`.
pub(crate) fn invalid(msg: impl Into<String>) -> OprobeError {
    OprobeError::new(ErrorCode::UsageInvalidArgument, msg)
}

// ---------------------------------------------------------------------------------------
// "Did you mean"
// ---------------------------------------------------------------------------------------

/// Levenshtein distance (small strings only).
pub(crate) fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != *cb);
            cur.push(sub.min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// The candidate closest to `input`, when it is plausibly what was meant (case-insensitive; a
/// candidate containing the input, or contained in it, counts as close).
pub(crate) fn suggest<'a>(
    input: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let key = input.trim().to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    candidates
        .into_iter()
        .filter_map(|k| {
            let kl = k.to_ascii_lowercase();
            if kl.contains(key.as_str()) || key.contains(kl.as_str()) {
                return Some((kl.len().abs_diff(key.len()).min(2), k));
            }
            // Edits: a third of the candidate, at least one (9.8: two edits of a three-letter
            // scheme took `foo` for `cos`).
            let d = distance(&key, &kl);
            (d <= (k.len() / 3).max(1)).then_some((d, k))
        })
        .min()
        .map(|(_, k)| k)
}

/// `did you mean `x`? (choose: a, b, c)` or just the choices.
pub(crate) fn choices_hint(input: &str, candidates: &[&str]) -> String {
    let all = candidates.join(", ");
    match suggest(input, candidates.iter().copied()) {
        Some(s) => format!("did you mean `{s}`? (choose: {all})"),
        None => format!("choose: {all}"),
    }
}

/// Pick one of `choices` (`(name, value)`, aliases allowed) for an input of kind `what`.
pub(crate) fn choice<T: Copy>(
    what: &str,
    raw: &str,
    choices: &[(&str, T)],
) -> Result<T, OprobeError> {
    let s = raw.trim().to_ascii_lowercase().replace('_', "-");
    if let Some((_, v)) = choices.iter().find(|(n, _)| *n == s) {
        return Ok(*v);
    }
    let mut names: Vec<&str> = choices.iter().map(|(n, _)| *n).collect();
    names.dedup();
    Err(invalid(format!("unknown {what} `{}`", raw.trim())).with_hint(choices_hint(raw, &names)))
}

// ---------------------------------------------------------------------------------------
// Numbers and quantities
// ---------------------------------------------------------------------------------------

/// A duration: `10s`, `500ms`, `1.5m`, `2h`, `250us` or plain seconds (`5`). Never negative.
pub fn duration(raw: &str) -> Result<Duration, OprobeError> {
    let s = raw.trim().to_ascii_lowercase();
    let examples = "examples: 10s, 500ms, 2m";
    if s.is_empty() {
        return Err(invalid("duration cannot be empty").with_hint(examples));
    }
    if s.starts_with('-') {
        return Err(invalid(format!("duration `{}` is negative", raw.trim()))
            .with_hint(format!("pass a non-negative duration ({examples})")));
    }
    let (num, mult) = if let Some(v) = s.strip_suffix("ms") {
        (v, 1e-3)
    } else if let Some(v) = s.strip_suffix("us").or_else(|| s.strip_suffix("µs")) {
        (v, 1e-6)
    } else if let Some(v) = s.strip_suffix('h') {
        (v, 3600.0)
    } else if let Some(v) = s.strip_suffix('m') {
        (v, 60.0)
    } else if let Some(v) = s.strip_suffix('s') {
        (v, 1.0)
    } else if let Some(v) = s.strip_suffix('d') {
        (v, 86_400.0)
    } else {
        (s.as_str(), 1.0)
    };
    let val: f64 = num.trim().parse().map_err(|_| {
        let unit = s.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
        let hint = match suggest(unit, ["ms", "s", "m", "h", "us", "d"]) {
            Some(u) if !unit.is_empty() => format!("did you mean `{}{u}`? ({examples})", {
                let n = &s[..s.len() - unit.len()];
                if n.is_empty() { "10" } else { n }
            }),
            _ => examples.to_owned(),
        };
        invalid(format!("invalid duration `{}`", raw.trim())).with_hint(hint)
    })?;
    if !val.is_finite() || val < 0.0 {
        return Err(invalid(format!(
            "invalid duration `{}`: must be a non-negative number",
            raw.trim()
        ))
        .with_hint(examples));
    }
    let secs = val * mult;
    if secs > 10.0 * 365.0 * 86_400.0 {
        return Err(invalid(format!("duration `{}` is too long", raw.trim())).with_hint(examples));
    }
    Ok(Duration::from_secs_f64(secs))
}

/// A duration greater than zero.
pub(crate) fn positive_duration(raw: &str) -> Result<Duration, OprobeError> {
    let d = duration(raw)?;
    if d.is_zero() {
        return Err(invalid(format!(
            "duration `{}` must be greater than zero",
            raw.trim()
        ))
        .with_hint("examples: 10s, 500ms, 2m"));
    }
    Ok(d)
}

/// A byte size: `4MiB`, `512KiB`, `1GB`, `65536`.
pub(crate) fn size(raw: &str) -> Result<ByteSize, OprobeError> {
    let s = raw.trim();
    let examples = "examples: 4MiB, 512KiB, 1GB, 65536";
    if s.is_empty() {
        return Err(invalid("size cannot be empty").with_hint(examples));
    }
    if s.starts_with('-') {
        return Err(invalid(format!("size `{s}` is negative")).with_hint(examples));
    }
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '_'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let num: f64 = num
        .replace('_', "")
        .parse()
        .map_err(|_| invalid(format!("invalid size `{s}`")).with_hint(examples))?;
    const UNITS: [(&str, f64); 14] = [
        ("", 1.0),
        ("b", 1.0),
        ("k", 1e3),
        ("kb", 1e3),
        ("ki", 1024.0),
        ("kib", 1024.0),
        ("m", 1e6),
        ("mb", 1e6),
        ("mi", 1048576.0),
        ("mib", 1048576.0),
        ("g", 1e9),
        ("gb", 1e9),
        ("gi", 1073741824.0),
        ("gib", 1073741824.0),
    ];
    let u = unit.trim().to_ascii_lowercase();
    let mult = match u.as_str() {
        "t" | "tb" => 1e12,
        "ti" | "tib" => 1024.0_f64.powi(4),
        _ => match UNITS.iter().find(|(n, _)| *n == u) {
            Some((_, m)) => *m,
            None => {
                let names = ["B", "KiB", "MiB", "GiB", "TiB", "KB", "MB", "GB", "TB"];
                return Err(
                    invalid(format!("unknown size unit `{}` in `{s}`", unit.trim()))
                        .with_hint(choices_hint(unit.trim(), &names)),
                );
            }
        },
    };
    if !num.is_finite() || num < 0.0 {
        return Err(invalid(format!("size `{s}` must be non-negative")).with_hint(examples));
    }
    Ok(ByteSize((num * mult).round() as u64))
}

/// A size greater than zero.
pub(crate) fn nonzero_size(raw: &str) -> Result<ByteSize, OprobeError> {
    let v = size(raw)?;
    if v.0 == 0 {
        return Err(
            invalid(format!("size `{}` must be greater than zero", raw.trim()))
                .with_hint("examples: 64KiB, 4MiB"),
        );
    }
    Ok(v)
}

fn number(what: &str, raw: &str) -> Result<f64, OprobeError> {
    let s = raw.trim();
    let v: f64 = s
        .parse()
        .map_err(|_| invalid(format!("invalid {what} `{s}`: not a number")))?;
    if !v.is_finite() {
        return Err(invalid(format!(
            "invalid {what} `{s}`: not a finite number"
        )));
    }
    Ok(v)
}

/// A finite number `>= 0` (money, volumes) for an input named `what`.
pub(crate) fn non_negative(what: &str, raw: &str) -> Result<f64, OprobeError> {
    let v = number(what, raw)?;
    if v < 0.0 {
        return Err(invalid(format!("{what} must be >= 0 (got {})", raw.trim())));
    }
    Ok(v)
}

/// A finite number `> 0` (an arrival rate in ops/s, a latency limit) for an input named `what`.
pub(crate) fn positive(what: &str, raw: &str) -> Result<f64, OprobeError> {
    let v = number(what, raw)?;
    if v <= 0.0 {
        return Err(invalid(format!("{what} must be > 0 (got {})", raw.trim())));
    }
    Ok(v)
}

/// A whole number of at least `min` for an input named `what` (rejected, never clamped).
pub(crate) fn count_at_least(what: &str, raw: &str, min: u64) -> Result<u64, OprobeError> {
    let s = raw.trim();
    let n: u64 = s
        .parse()
        .map_err(|_| invalid(format!("invalid {what} `{s}`: not a whole number")))?;
    if n < min {
        return Err(invalid(format!("{what} must be at least {min} (got {n})")));
    }
    Ok(n)
}

/// A share (`1%`, `0.5 %`, or a fraction `0.01`), within 0..1.
pub fn share(what: &str, raw: &str) -> Result<f64, OprobeError> {
    let t = raw.trim();
    let r = match t.strip_suffix('%') {
        Some(p) => p.trim().parse::<f64>().map(|x| x / 100.0),
        None => t.parse::<f64>(),
    }
    .map_err(|_| invalid(format!("invalid {what} `{t}`")).with_hint("examples: 1%, 0.01"))?;
    if !(0.0..=1.0).contains(&r) {
        return Err(
            invalid(format!("{what} must be between 0% and 100% (got {t})"))
                .with_hint("examples: 1%, 0.01"),
        );
    }
    Ok(r)
}

/// A boolean: `true|false`, `on|off`, `yes|no`, `1|0`.
pub(crate) fn boolean(what: &str, raw: &str) -> Result<bool, OprobeError> {
    choice(
        what,
        raw,
        &[
            ("true", true),
            ("on", true),
            ("yes", true),
            ("1", true),
            ("false", false),
            ("off", false),
            ("no", false),
            ("0", false),
        ],
    )
}

// ---------------------------------------------------------------------------------------
// Domain values
// ---------------------------------------------------------------------------------------

/// A workload preset.
pub(crate) fn preset(raw: &str) -> Result<Preset, OprobeError> {
    let s = raw.trim().to_ascii_lowercase().replace('_', "-");
    if let Some(p) = Preset::ALL.iter().find(|p| p.slug() == s) {
        return Ok(*p);
    }
    let names: Vec<&str> = Preset::ALL.iter().map(|p| p.slug()).collect();
    Err(invalid(format!("unknown preset `{}`", raw.trim())).with_hint(choices_hint(raw, &names)))
}

/// A key popularity pattern: `uniform`, `zipf[:S]`, `hotset[:F/P]`.
pub(crate) fn access(raw: &str) -> Result<Access, OprobeError> {
    let s = raw.trim().to_ascii_lowercase();
    let hint = "uniform | zipf:1.1 | hotset:0.2/0.8 | shuffle";
    if s == "uniform" {
        return Ok(Access::Uniform);
    }
    if s == "shuffle" {
        return Ok(Access::Shuffle);
    }
    if let Some(v) = s.strip_prefix("zipf") {
        let v = v.trim_start_matches([':', '=']);
        let exp = if v.is_empty() {
            1.1
        } else {
            v.parse::<f64>().map_err(|_| {
                invalid(format!("invalid zipf exponent in `{}`", raw.trim())).with_hint(hint)
            })?
        };
        if !(exp.is_finite() && exp > 0.0) {
            return Err(
                invalid(format!("zipf exponent must be > 0 (got `{}`)", raw.trim()))
                    .with_hint(hint),
            );
        }
        return Ok(Access::Zipf(exp));
    }
    if let Some(v) = s.strip_prefix("hotset") {
        let v = v.trim_start_matches([':', '=']);
        let (f, p) = if v.is_empty() {
            ("0.2", "0.8")
        } else {
            v.split_once('/').ok_or_else(|| {
                invalid(format!(
                    "invalid hotset `{}`: expected FRACTION/PROBABILITY",
                    raw.trim()
                ))
                .with_hint(hint)
            })?
        };
        let parse = |x: &str| {
            x.trim()
                .parse::<f64>()
                .map_err(|_| invalid(format!("invalid hotset `{}`", raw.trim())).with_hint(hint))
        };
        let (fraction, probability) = (parse(f)?, parse(p)?);
        if !((0.0..=1.0).contains(&fraction) && (0.0..=1.0).contains(&probability)) {
            return Err(invalid(format!(
                "hotset fractions must be within 0..1 (got `{}`)",
                raw.trim()
            ))
            .with_hint(hint));
        }
        return Ok(Access::Hotset {
            fraction,
            probability,
        });
    }
    Err(
        invalid(format!("unknown access pattern `{}`", raw.trim())).with_hint(
            match suggest(&s, ["uniform", "zipf", "hotset"]) {
                Some(x) => format!("did you mean `{x}`? ({hint})"),
                None => hint.to_owned(),
            },
        ),
    )
}

/// A `lab://` scenario name.
pub(crate) fn lab_scenario(raw: &str) -> Result<crate::lab::Scenario, OprobeError> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Ok(crate::lab::Scenario::Clean);
    }
    crate::lab::Scenario::ALL
        .into_iter()
        .find(|x| x.name() == s)
        .ok_or_else(|| {
            // The listed scenarios (the app's six); a typo of an unlisted one still finds it.
            let listed: Vec<&str> = crate::lab::Scenario::LISTED
                .iter()
                .map(|x| x.name())
                .collect();
            let all: Vec<&str> = crate::lab::Scenario::ALL.iter().map(|x| x.name()).collect();
            let hint = match suggest(&s, all.iter().copied()) {
                Some(m) => format!("did you mean `{m}`? (scenarios: {})", listed.join(", ")),
                None => format!("scenarios: {}", listed.join(", ")),
            };
            invalid(format!(
                "unknown lab scenario `{}` (scenarios: {})",
                raw.trim(),
                listed.join(", ")
            ))
            .with_hint(hint)
        })
}

/// URL schemes oprobe resolves, with the OpenDAL service each maps to.
pub(crate) const SCHEMES: &[(&str, &str)] = &[
    ("s3", "s3"),
    ("s3a", "s3"),
    ("r2", "s3"),
    ("minio", "s3"),
    ("gs", "gcs"),
    ("gcs", "gcs"),
    ("azblob", "azblob"),
    ("az", "azblob"),
    ("azure", "azblob"),
    ("azdls", "azdls"),
    ("azfile", "azfile"),
    ("oss", "oss"),
    ("cos", "cos"),
    ("obs", "obs"),
    ("tos", "tos"),
    ("b2", "b2"),
    ("swift", "swift"),
    ("webdav", "webdav"),
    ("webdavs", "webdav"),
    ("webhdfs", "webhdfs"),
    ("upyun", "upyun"),
    ("http", "http"),
    ("https", "http"),
    ("fs", "fs"),
    ("file", "fs"),
    ("memory", "memory"),
    ("mem", "memory"),
    ("lab", "lab"),
];

/// The OpenDAL service of a URL scheme (`s3a` → `s3`, `gs` → `gcs`, …).
pub(crate) fn scheme(raw: &str) -> Result<&'static str, OprobeError> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some((_, svc)) = SCHEMES.iter().find(|(n, _)| *n == s) {
        return Ok(svc);
    }
    // Only what this build can open.
    let names: Vec<&str> = SCHEMES
        .iter()
        .filter(|(_, svc)| crate::engine::operator::missing_service_feature(svc).is_none())
        .map(|(n, _)| *n)
        .collect();
    Err(
        invalid(format!("unsupported storage scheme `{}`", raw.trim())).with_hint(format!(
            "{} (examples: s3://bucket/prefix, gcs://bucket, fs:///tmp/bench, memory://, lab://demo)",
            choices_hint(&s, &names)
        )),
    )
}

/// The examples every URL error points at.
pub(crate) const URL_EXAMPLES: &str = "examples: s3://bucket/prefix, gcs://bucket, azblob://container, fs:///tmp/bench, memory://, lab://demo";

/// Syntax of a storage URL (`SCHEME://…`): the scheme must be known and bucket-style schemes
/// need a bucket (or container). Returns the OpenDAL service. Resolution of the URL into a
/// target (`TargetSpec::from_url`) raises the same errors.
pub(crate) fn storage_url(raw: &str) -> Result<&'static str, OprobeError> {
    let s = raw.trim();
    let Some((sch, rest)) = s.split_once("://") else {
        return Err(
            invalid(format!("invalid storage URL `{s}`: no `SCHEME://`")).with_hint(URL_EXAMPLES),
        );
    };
    let svc = scheme(sch)?;
    if svc == "http" {
        if let Some(url) = cloud_url(s) {
            return storage_url(&url);
        }
        if crate::engine::operator::missing_service_feature("http").is_some() {
            return Err(web_address(s));
        }
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if let Some(what) = bucket_kind(svc)
        && host.is_empty()
    {
        return Err(missing_bucket(&sch.to_ascii_lowercase(), what));
    }
    Ok(svc)
}

/// The storage URL of a pasted `https://` address of a cloud bucket, `None` for any other
/// address:
/// - S3, virtual-hosted (`https://BUCKET.s3[.REGION].amazonaws.com/KEY`) or path-style
///   (`https://s3[.REGION].amazonaws.com/BUCKET/KEY`) → `s3://BUCKET/KEY[?region=REGION]`;
/// - GCS (`https://storage.googleapis.com/BUCKET/KEY`, `https://BUCKET.storage.googleapis.com/KEY`)
///   → `gs://BUCKET/KEY`;
/// - a bucket's page in the S3 or GCS console → its `s3://` or `gs://` URL;
/// - Azure Blob (`https://ACCOUNT.blob.core.windows.net/CONTAINER/KEY`) →
///   `azblob://CONTAINER/KEY?endpoint=https://ACCOUNT.blob.core.windows.net`.
///
/// The address's query (a pre-signed URL's signature) is never kept.
pub(crate) fn cloud_url(raw: &str) -> Option<String> {
    let u = url::Url::parse(raw.trim()).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.port().is_some() {
        return None;
    }
    let host = u.host_str()?.to_ascii_lowercase();
    let segments: Vec<&str> = u.path().split('/').filter(|p| !p.is_empty()).collect();
    // `SCHEME://BUCKET/KEY…` (the key may be empty).
    let join = |scheme: &str, bucket: &str, rest: &[&str]| -> Option<String> {
        if bucket.is_empty() {
            return None;
        }
        let mut out = format!("{scheme}://{bucket}");
        for p in rest {
            out.push('/');
            out.push_str(p);
        }
        Some(out)
    };
    // The S3 console (`https://[REGION.]console.aws.amazon.com/s3/buckets/BUCKET?prefix=P`,
    // `…/s3/object/BUCKET?prefix=KEY`): the bucket in the path, the prefix and region in the
    // query (the region of the host when the query has none).
    if let Some(sub) = host.strip_suffix("console.aws.amazon.com")
        && (sub.is_empty() || sub.ends_with('.'))
    {
        let ["s3", "buckets" | "object", bucket] = segments[..] else {
            return None;
        };
        let query = |k: &str| u.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v);
        let prefix = query("prefix").unwrap_or_default();
        let rest: Vec<&str> = prefix.split('/').filter(|p| !p.is_empty()).collect();
        let mut out = join("s3", bucket, &rest)?;
        let region = query("region")
            .map(|r| r.into_owned())
            .or_else(|| sub.strip_suffix('.').map(str::to_owned))
            .filter(|r| aws_region(r));
        if let Some(r) = region {
            out += &format!("?region={r}");
        }
        return Some(out);
    }
    // The GCS console (`https://console.cloud.google.com/storage/browser/BUCKET/PREFIX`,
    // `…/storage/browser/_details/BUCKET/KEY`); `;tab=objects` and the like are the page's.
    if host == "console.cloud.google.com" {
        let segments: Vec<&str> = segments
            .iter()
            .map(|p| p.split(';').next().unwrap_or_default())
            .filter(|p| !p.is_empty())
            .collect();
        let rest = match segments[..] {
            ["storage", "browser", "_details", ref rest @ ..] => rest,
            ["storage", "browser", ref rest @ ..] => rest,
            _ => return None,
        };
        let (bucket, rest) = rest.split_first()?;
        return join("gs", bucket, rest);
    }
    if let Some(stem) = host
        .strip_suffix(".amazonaws.com")
        .or_else(|| host.strip_suffix(".amazonaws.com.cn"))
    {
        let labels: Vec<&str> = stem.split('.').collect();
        let i = labels
            .iter()
            .position(|l| *l == "s3" || l.strip_prefix("s3-").is_some_and(aws_region))?;
        let region = match labels[i].strip_prefix("s3-") {
            Some(r) => Some(r),
            None => labels[i + 1..]
                .iter()
                .copied()
                .find(|l| *l != "dualstack")
                .filter(|r| aws_region(r)),
        };
        // Anything else after `s3` (`s3-accesspoint`, `s3-control`, …) is not a bucket's address.
        if !labels[i + 1..]
            .iter()
            .all(|l| *l == "dualstack" || Some(*l) == region)
        {
            return None;
        }
        let mut out = if i == 0 {
            let (bucket, rest) = segments.split_first()?;
            join("s3", bucket, rest)?
        } else {
            join("s3", &labels[..i].join("."), &segments)?
        };
        if let Some(r) = region {
            out += &format!("?region={r}");
        }
        return Some(out);
    }
    if host == "storage.googleapis.com" || host == "storage.cloud.google.com" {
        let (bucket, rest) = segments.split_first()?;
        return join("gs", bucket, rest);
    }
    if let Some(bucket) = host.strip_suffix(".storage.googleapis.com") {
        return join("gs", bucket, &segments);
    }
    if let Some(account) = host.strip_suffix(".blob.core.windows.net")
        && !account.is_empty()
        && !account.contains('.')
    {
        let (container, rest) = segments.split_first()?;
        let out = join("azblob", container, rest)?;
        return Some(format!("{out}?endpoint=https://{host}"));
    }
    // S3-compatible clouds addressed as `https://BUCKET.ENDPOINT/KEY` or
    // `https://ENDPOINT/BUCKET/KEY`: the host's suffix, how many labels before it name the
    // endpoint, and the scheme and query those labels map to (`None`: not a bucket's address).
    type Endpoint = fn(&[&str]) -> Option<(&'static str, String)>;
    let clouds: [(&str, usize, Endpoint); 6] = [
        (".r2.cloudflarestorage.com", 1, |l| {
            Some(("r2", format!("account_id={}", l[0])))
        }),
        (".aliyuncs.com", 1, |l| {
            l[0].starts_with("oss-")
                .then(|| ("oss", format!("endpoint=https://{}.aliyuncs.com", l[0])))
        }),
        (".myqcloud.com", 2, |l| {
            (l[0] == "cos").then(|| ("cos", format!("endpoint=https://cos.{}.myqcloud.com", l[1])))
        }),
        (".myhuaweicloud.com", 2, |l| {
            (l[0] == "obs").then(|| {
                (
                    "obs",
                    format!("endpoint=https://obs.{}.myhuaweicloud.com", l[1]),
                )
            })
        }),
        (".volces.com", 1, |l| {
            let tos = l[0];
            let endpoint = format!("endpoint=https://{tos}.volces.com");
            if let Some(region) = tos.strip_prefix("tos-s3-").filter(|r| !r.is_empty()) {
                Some(("s3", format!("{endpoint}&region={region}")))
            } else {
                let region = tos.strip_prefix("tos-").filter(|r| !r.is_empty())?;
                Some(("tos", format!("{endpoint}&region={region}")))
            }
        }),
        (".backblazeb2.com", 2, |l| {
            (l[0] == "s3").then(|| {
                let region = l[1];
                (
                    "s3",
                    format!("endpoint=https://s3.{region}.backblazeb2.com&region={region}"),
                )
            })
        }),
    ];
    for (suffix, n, endpoint) in clouds {
        let Some(stem) = host.strip_suffix(suffix) else {
            continue;
        };
        let labels: Vec<&str> = stem.split('.').filter(|l| !l.is_empty()).collect();
        let (bucket, ep) = labels.split_at(labels.len().checked_sub(n)?);
        let (scheme, query) = endpoint(ep)?;
        let out = if bucket.is_empty() {
            let (bucket, rest) = segments.split_first()?;
            join(scheme, bucket, rest)?
        } else {
            join(scheme, &bucket.join("."), &segments)?
        };
        return Some(format!("{out}?{query}"));
    }
    None
}

/// `eu-west-1`, `us-gov-west-1`, `cn-north-1`: the shape of an AWS region's name (a
/// two-letter area first, so `website-us-east-1` or `fips-us-east-1`, the labels of hosts that
/// are not a bucket's API endpoint, are not one).
fn aws_region(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() >= 3
        && parts[0].len() == 2
        && parts[0].chars().all(|c| c.is_ascii_lowercase())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric()))
        && parts
            .last()
            .is_some_and(|p| p.chars().all(|c| c.is_ascii_digit()))
}

/// The error of an `http(s)://` address that is not a cloud bucket's, in a build without
/// OpenDAL's `http` service: such an address is usually an S3-compatible server, which takes
/// it as its endpoint. An AWS address that is not a bucket's API endpoint (an S3 website, an
/// access point) gets the generic examples. The message never repeats the address's query (a
/// pre-signed signature, a SAS token) or credentials.
fn web_address(raw: &str) -> OprobeError {
    let aws = |h: &str| h.ends_with(".amazonaws.com") || h.ends_with(".amazonaws.com.cn");
    let hint = match url::Url::parse(raw) {
        Ok(u) if u.host_str().is_some_and(|h| !h.is_empty() && !aws(h)) => {
            let mut endpoint = format!("{}://{}", u.scheme(), u.host_str().unwrap_or_default());
            if let Some(p) = u.port() {
                endpoint += &format!(":{p}");
            }
            let path = u.path().trim_matches('/');
            let target = if path.is_empty() {
                "s3://BUCKET".to_owned()
            } else {
                format!("s3://{path}")
            };
            format!("for an S3-compatible server, use `{target} --set options.endpoint={endpoint}`")
        }
        _ => URL_EXAMPLES.to_owned(),
    };
    let shown = crate::util::display_url(raw);
    invalid(format!("`{shown}` is a web address, not a storage URL")).with_hint(hint)
}

/// `bucket` / `container` for services addressed by one, `None` otherwise.
pub(crate) fn bucket_kind(service: &str) -> Option<&'static str> {
    match service {
        "s3" | "gcs" | "oss" | "cos" | "b2" | "obs" | "tos" => Some("bucket"),
        "azblob" => Some("container"),
        _ => None,
    }
}

/// The error of a bucket-style URL without its bucket.
pub(crate) fn missing_bucket(scheme: &str, what: &str) -> OprobeError {
    invalid(format!("`{scheme}://` URL needs a {what}"))
        .with_hint(format!("put the {what} first: {scheme}://my-{what}/prefix"))
}

/// An HTTP(S) endpoint URL with a host (`--endpoint`).
pub(crate) fn endpoint(raw: &str) -> Result<String, OprobeError> {
    let s = raw.trim();
    let hint = "examples: https://s3.eu-west-1.amazonaws.com, http://127.0.0.1:9000";
    let u = url::Url::parse(s)
        .map_err(|_| invalid(format!("invalid endpoint `{s}`")).with_hint(hint))?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err(invalid(format!(
            "invalid endpoint `{s}`: the scheme must be http or https, not `{}`",
            u.scheme()
        ))
        .with_hint(hint));
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Err(invalid(format!("invalid endpoint `{s}`: no host")).with_hint(hint));
    }
    Ok(s.to_owned())
}

/// `KEY=VALUE` (an `--option` or a `--set`).
pub(crate) fn key_value(what: &str, raw: &str) -> Result<(String, String), OprobeError> {
    match raw.split_once('=') {
        Some((k, v)) if !k.trim().is_empty() => Ok((k.trim().to_owned(), v.trim().to_owned())),
        _ => Err(
            invalid(format!("invalid {what} `{raw}`: expected KEY=VALUE"))
                .with_hint(format!("e.g. {what} concurrency=8")),
        ),
    }
}

/// clap `value_parser`s: validate with the typed parsers above and keep the text as typed, so
/// a bad flag is rejected before anything runs with the same code and hint as everywhere else
/// (`cli::parse_cli` reads the [`OprobeError`] back out of clap's error).
pub mod clap {
    use super::*;

    pub fn duration(s: &str) -> Result<String, OprobeError> {
        super::duration(s).map(|_| s.trim().to_owned())
    }
    pub fn positive_duration(s: &str) -> Result<String, OprobeError> {
        super::positive_duration(s).map(|_| s.trim().to_owned())
    }
    pub fn size(s: &str) -> Result<String, OprobeError> {
        super::size(s).map(|_| s.trim().to_owned())
    }
    pub fn nonzero_size(s: &str) -> Result<String, OprobeError> {
        super::nonzero_size(s).map(|_| s.trim().to_owned())
    }
    /// A size, or a size distribution (`dist:lognormal(256KiB,1.5)`, `file:PATH`).
    pub fn object_size(s: &str) -> Result<String, OprobeError> {
        if crate::config::SizeDist::is_dist(s) {
            s.parse::<crate::config::SizeDist>()
                .map(|_| s.trim().to_owned())
        } else {
            nonzero_size(s)
        }
    }
    pub fn share(s: &str) -> Result<String, OprobeError> {
        super::share("share", s).map(|_| s.trim().to_owned())
    }
    pub fn preset(s: &str) -> Result<String, OprobeError> {
        super::preset(s).map(|_| s.trim().to_owned())
    }
    pub fn lab_scenario(s: &str) -> Result<String, OprobeError> {
        super::lab_scenario(s).map(|_| s.trim().to_owned())
    }
    pub fn key_value(s: &str) -> Result<String, OprobeError> {
        super::key_value("PATH=VALUE", s).map(|_| s.to_owned())
    }
    /// Arrival rates, latency limits: finite and `> 0`.
    pub fn positive(s: &str) -> Result<f64, OprobeError> {
        super::positive("value", s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code<T: std::fmt::Debug>(r: Result<T, OprobeError>) -> (ErrorCode, String) {
        let e = r.unwrap_err();
        (e.code, e.hint.unwrap_or_default())
    }

    #[test]
    fn durations() {
        assert_eq!(duration("10s").unwrap(), Duration::from_secs(10));
        assert_eq!(duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(duration("1.5m").unwrap(), Duration::from_secs(90));
        assert_eq!(duration("5").unwrap(), Duration::from_secs(5));
        assert_eq!(duration("2d").unwrap(), Duration::from_secs(172_800));
        let (c, h) = code(duration("5x"));
        assert_eq!(c, ErrorCode::UsageInvalidArgument);
        assert!(h.contains("10s"), "{h}");
        let (_, h) = code(duration("5sec"));
        assert!(h.contains("did you mean `5s`"), "{h}");
        assert!(duration("-3s").unwrap_err().message.contains("negative"));
        assert!(duration("").is_err());
        assert!(duration("inf").is_err());
        assert!(positive_duration("0s").is_err());
    }

    #[test]
    fn sizes() {
        assert_eq!(size("4MiB").unwrap(), ByteSize::mib(4));
        assert_eq!(size("1GB").unwrap(), ByteSize(1_000_000_000));
        assert_eq!(size("65_536").unwrap(), ByteSize(65536));
        let (_, h) = code(size("4MiBs"));
        assert!(h.contains("MiB"), "{h}");
        assert!(size("-1KiB").is_err());
        assert!(nonzero_size("0").is_err());
        assert!(nonzero_size("1").is_ok());
    }

    #[test]
    fn shares_and_numbers() {
        assert_eq!(share("x", "1%").unwrap(), 0.01);
        assert_eq!(share("x", "0.5").unwrap(), 0.5);
        assert!(share("x", "150%").is_err());
        assert!(non_negative("x", "-1").is_err());
        assert!(positive("x", "0").is_err());
        assert!(non_negative("x", "NaN").is_err());
        assert_eq!(count_at_least("x", "3", 1).unwrap(), 3);
        assert!(count_at_least("x", "0", 1).is_err());
        assert!(boolean("x", "on").unwrap());
        assert!(!boolean("x", "No").unwrap());
    }

    #[test]
    fn presets_access_and_providers() {
        assert_eq!(preset("small_files").unwrap(), Preset::SmallFiles);
        assert!(preset("parquet").is_err());
        assert_eq!(preset("large-objects").unwrap(), Preset::LargeObjects);
        assert_eq!(preset("lake").unwrap(), Preset::Lake);
        assert_eq!(preset("dataset").unwrap(), Preset::Dataset);
        assert_eq!(access("shuffle").unwrap(), Access::Shuffle);
        assert_eq!(Access::Shuffle.to_string(), "shuffle");
        let (c, h) = code(preset("range-raeds"));
        assert_eq!(c, ErrorCode::UsageInvalidArgument);
        assert!(h.contains("did you mean `range-reads`"), "{h}");
        let (_, h) = code(preset("zzzzzz"));
        assert!(h.starts_with("choose:"), "{h}");
        assert_eq!(access("zipf:1.2").unwrap(), Access::Zipf(1.2));
        assert_eq!(access("zipf").unwrap(), Access::Zipf(1.1));
        assert_eq!(
            access("hotset:0.1/0.9").unwrap(),
            Access::Hotset {
                fraction: 0.1,
                probability: 0.9
            }
        );
        let (_, h) = code(access("unifrom"));
        assert!(h.contains("did you mean `uniform`"), "{h}");
        assert!(access("weird").is_err());
        assert!(access("zipf:-1").is_err());
        assert!(access("hotset:2/0.5").is_err());
    }

    /// A pasted address of a cloud bucket is the bucket's storage URL.
    #[test]
    fn cloud_addresses_map_to_storage_urls() {
        let m = |s: &str| cloud_url(s);
        // S3: virtual-hosted and path-style, with and without a region.
        assert_eq!(
            m("https://my-bucket.s3.amazonaws.com/data/x").as_deref(),
            Some("s3://my-bucket/data/x")
        );
        assert_eq!(
            m("https://my.bucket.s3.eu-west-1.amazonaws.com/").as_deref(),
            Some("s3://my.bucket?region=eu-west-1")
        );
        assert_eq!(
            m("https://b.s3-us-west-2.amazonaws.com/k").as_deref(),
            Some("s3://b/k?region=us-west-2")
        );
        assert_eq!(
            m("https://b.s3.dualstack.ap-south-1.amazonaws.com/k").as_deref(),
            Some("s3://b/k?region=ap-south-1")
        );
        assert_eq!(
            m("https://s3.amazonaws.com/b/p/q").as_deref(),
            Some("s3://b/p/q")
        );
        assert_eq!(
            m("http://s3.eu-central-1.amazonaws.com/b").as_deref(),
            Some("s3://b?region=eu-central-1")
        );
        // A pre-signed URL's signature is dropped.
        assert_eq!(
            m("https://b.s3.amazonaws.com/k?X-Amz-Signature=abc").as_deref(),
            Some("s3://b/k")
        );
        // GCS, both forms.
        assert_eq!(
            m("https://storage.googleapis.com/b/p").as_deref(),
            Some("gs://b/p")
        );
        assert_eq!(
            m("https://b.storage.googleapis.com/p").as_deref(),
            Some("gs://b/p")
        );
        // Azure Blob: the container, at the account's endpoint.
        assert_eq!(
            m("https://acct.blob.core.windows.net/c/p").as_deref(),
            Some("azblob://c/p?endpoint=https://acct.blob.core.windows.net")
        );
        // Not a bucket's address.
        for s in [
            "https://b.s3-website-us-east-1.amazonaws.com/k",
            "https://b.s3-website.eu-west-1.amazonaws.com/k",
            "https://b.s3-fips-us-gov-west-1.amazonaws.com/k",
            "https://s3.amazonaws.com/",
            "https://ap-123.s3-accesspoint.eu-west-1.amazonaws.com/k",
            "https://ec2.amazonaws.com/",
            "https://acct.blob.core.windows.net/",
            "https://minio.local:9000/b/x",
            "https://example.com/b",
            "s3://b/x",
        ] {
            assert_eq!(m(s), None, "{s}");
        }
        // The URL check accepts them as the service they map to.
        assert_eq!(storage_url("https://b.s3.amazonaws.com/x").unwrap(), "s3");
        assert_eq!(
            storage_url("https://acct.blob.core.windows.net/c").unwrap(),
            "azblob"
        );
        // Any other web address, without OpenDAL's http service: the endpoint to set.
        if crate::engine::operator::missing_service_feature("http").is_some() {
            let e = storage_url("https://minio.local:9000/b/x").unwrap_err();
            assert_eq!(e.code, ErrorCode::UsageInvalidArgument);
            assert_eq!(
                e.hint.as_deref(),
                Some(
                    "for an S3-compatible server, use `s3://b/x --set options.endpoint=https://minio.local:9000`"
                )
            );
            // An S3 website address is not an endpoint to set.
            let e = storage_url("https://b.s3-website-us-east-1.amazonaws.com/k").unwrap_err();
            assert_eq!(e.hint.as_deref(), Some(URL_EXAMPLES));
        }
    }

    /// A pasted address's signature (a pre-signed URL, a SAS token) and credentials never
    /// appear in the error.
    #[test]
    fn a_web_address_error_never_repeats_its_secrets() {
        let e = web_address(
            "https://user:hunter2@minio.local:9000/b/x?X-Amz-Signature=deadbeef&sig=sastoken#frag",
        );
        let text = format!("{} {}", e.message, e.hint.as_deref().unwrap_or_default());
        for secret in [
            "hunter2",
            "user:",
            "deadbeef",
            "sastoken",
            "X-Amz-Signature",
            "sig=",
        ] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        assert!(
            e.message.contains("https://minio.local:9000/b/x"),
            "{}",
            e.message
        );
    }

    #[test]
    fn urls_schemes_buckets_endpoints() {
        assert_eq!(scheme("S3A").unwrap(), "s3");
        assert_eq!(storage_url("gs://b/x").unwrap(), "gcs");
        let (c, h) = code(storage_url("foo://bar"));
        assert_eq!(c, ErrorCode::UsageInvalidArgument);
        assert!(h.contains("choose:") || h.contains("did you mean"), "{h}");
        let (_, h) = code(storage_url("s4://bar"));
        assert!(h.contains("did you mean `s3`"), "{h}");
        assert!(storage_url("s3://").unwrap_err().message.contains("bucket"));
        assert!(storage_url("s3:///x").is_err());
        assert!(
            storage_url("azblob://")
                .unwrap_err()
                .message
                .contains("container")
        );
        assert!(storage_url("memory://").is_ok());
        assert!(storage_url("bucket/x").is_err());
        // Only the schemes of this build are offered.
        let (_, h) = code(storage_url("ftp://x"));
        assert!(h.contains("s3"), "{h}");
        assert_eq!(
            h.contains("azdls"),
            crate::engine::operator::missing_service_feature("azdls").is_none(),
            "{h}"
        );
        assert!(endpoint("https://s3.example.com").is_ok());
        assert!(endpoint("ftp://x").is_err());
        assert!(endpoint("not a url").is_err());
        assert!(lab_scenario("demo").is_ok());
        // Unlisted scenarios still run; an unknown one lists the six.
        assert!(lab_scenario("hotkey").is_ok());
        let h = lab_scenario("bogus").unwrap_err().hint.unwrap();
        assert_eq!(
            h,
            "scenarios: demo, throttle, stragglers, bandwidth, flaky, ratelimit"
        );
        assert!(
            lab_scenario("dmeo")
                .unwrap_err()
                .hint
                .unwrap()
                .contains("demo")
        );
    }

    #[test]
    fn key_values() {
        assert_eq!(
            key_value("--set", "concurrency = 8").unwrap(),
            ("concurrency".into(), "8".into())
        );
        assert!(key_value("--set", "novalue").is_err());
        assert!(key_value("--set", "=x").is_err());
    }

    #[test]
    fn suggestions() {
        assert_eq!(
            suggest("concurency", ["concurrency", "warmup"]),
            Some("concurrency")
        );
        assert_eq!(suggest("zzzzzz", ["concurrency", "warmup"]), None);
        assert_eq!(suggest("", ["a"]), None);
        assert_eq!(suggest("foo", ["cos", "gcs", "s3"]), None);
        assert_eq!(suggest("s4", ["cos", "gcs", "s3"]), Some("s3"));
        assert_eq!(suggest("gsc", ["cos", "gcs", "s3"]), None);
        assert_eq!(suggest("azbob", ["azblob", "s3"]), Some("azblob"));
    }

    /// A link copied from the S3 or GCS console names the bucket (and the prefix or object) it
    /// shows; 10.1's first cut read only the storage endpoints, so a console link dropped on
    /// the app opened nothing.
    #[test]
    fn console_links_map_to_their_bucket() {
        let cases = [
            (
                "https://s3.console.aws.amazon.com/s3/buckets/my-bkt?region=eu-west-1&prefix=logs/2026/&showversions=false",
                Some("s3://my-bkt/logs/2026?region=eu-west-1"),
            ),
            (
                "https://eu-west-1.console.aws.amazon.com/s3/buckets/my-bkt",
                Some("s3://my-bkt?region=eu-west-1"),
            ),
            (
                "https://us-east-1.console.aws.amazon.com/s3/object/my-bkt?region=us-east-1&bucketType=general&prefix=data/part-0.parquet",
                Some("s3://my-bkt/data/part-0.parquet?region=us-east-1"),
            ),
            (
                "https://console.cloud.google.com/storage/browser/my-bkt/tables/t1;tab=objects?project=p1",
                Some("gs://my-bkt/tables/t1"),
            ),
            (
                "https://console.cloud.google.com/storage/browser/_details/my-bkt/tables/t1/f.parquet?project=p1",
                Some("gs://my-bkt/tables/t1/f.parquet"),
            ),
            // Console pages that name no bucket.
            (
                "https://s3.console.aws.amazon.com/s3/buckets?region=eu-west-1",
                None,
            ),
            ("https://us-east-1.console.aws.amazon.com/ec2/home", None),
            (
                "https://console.cloud.google.com/storage/browser?project=p1",
                None,
            ),
            ("https://console.cloud.google.com/compute/instances", None),
        ];
        for (link, want) in cases {
            assert_eq!(cloud_url(link).as_deref(), want, "{link}");
        }
    }

    #[test]
    fn cloud_urls_map_oss_cos_obs_tos_r2_and_b2_and_strip_signatures() {
        assert_eq!(
            cloud_url("https://my-bkt.oss-cn-hangzhou.aliyuncs.com/dir/k?OSSAccessKeyId=abc&Signature=secret").as_deref(),
            Some("oss://my-bkt/dir/k?endpoint=https://oss-cn-hangzhou.aliyuncs.com")
        );
        assert_eq!(
            cloud_url("https://my-bkt-125000.cos.ap-shanghai.myqcloud.com/a/b?q-signature=secret")
                .as_deref(),
            Some("cos://my-bkt-125000/a/b?endpoint=https://cos.ap-shanghai.myqcloud.com")
        );
        assert_eq!(
            cloud_url("https://my-bkt.obs.cn-north-4.myhuaweicloud.com/p/q").as_deref(),
            Some("obs://my-bkt/p/q?endpoint=https://obs.cn-north-4.myhuaweicloud.com")
        );
        assert_eq!(
            cloud_url("https://my-bkt.tos-cn-beijing.volces.com/x").as_deref(),
            Some("tos://my-bkt/x?endpoint=https://tos-cn-beijing.volces.com&region=cn-beijing")
        );
        assert_eq!(
            cloud_url("https://my-bkt.tos-s3-cn-beijing.volces.com/x").as_deref(),
            Some("s3://my-bkt/x?endpoint=https://tos-s3-cn-beijing.volces.com&region=cn-beijing")
        );
        assert_eq!(
            cloud_url("https://acct123.r2.cloudflarestorage.com/assets/logo.png?X-Amz-Signature=s")
                .as_deref(),
            Some("r2://assets/logo.png?account_id=acct123")
        );
        assert_eq!(
            cloud_url("https://my-bkt.s3.us-west-004.backblazeb2.com/f.parquet").as_deref(),
            Some(
                "s3://my-bkt/f.parquet?endpoint=https://s3.us-west-004.backblazeb2.com&region=us-west-004"
            )
        );
    }
}
