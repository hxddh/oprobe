//! The operator's fields: one table of every `PATH` `--set`, the app's editor and the diff know.
//!
//! Before 10, the path schema was written out by hand in `SET_PATHS`, the app's sections, its
//! `value_of` and two `layer_of`s with different rules. `FIELDS` is now the only list:
//! [`set_paths`] and the app's sections are derived from it, and [`value_of`] reads any field
//! through the same flattening the diff uses.

use super::OperatorSpec;

/// What kind of value a field holds (decides its control and how its value reads).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// A layer in or out of the stack (`layers.NAME`): `on` or `off`.
    Layer,
    Count,
    /// A decimal number (`layers.tail_cut.safety_factor`).
    Number,
    Size,
    Duration,
    /// `on` or `off`.
    Switch,
    /// One of a few words (`http.version`).
    Choice(&'static [&'static str]),
    /// Free text (`http.proxy`, `http.ca_cert`).
    Text,
}

/// One value of the operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub path: &'static str,
    pub kind: FieldKind,
    /// The OpenDAL API it sets.
    pub api: &'static str,
    /// Shown in the app's operator editor (a proxy, a CA bundle or skipping TLS checks are
    /// settings of the machine, not tuning).
    pub editable: bool,
}

const fn f(path: &'static str, kind: FieldKind, api: &'static str) -> Field {
    Field {
        path,
        kind,
        api,
        editable: true,
    }
}

const fn hidden(path: &'static str, kind: FieldKind, api: &'static str) -> Field {
    Field {
        path,
        kind,
        api,
        editable: false,
    }
}

use FieldKind::*;

/// Every field of the operator, a layer before its parameters, in the app's order. `url` and
/// `options.KEY` are not fields: they name the service ([`set_paths`] adds them).
pub(crate) const FIELDS: &[Field] = &[
    f("layers.concurrent_limit", Layer, "ConcurrentLimitLayer"),
    f(
        "layers.concurrent_limit.http",
        Count,
        "with_http_concurrent_limit",
    ),
    f(
        "layers.concurrent_limit.operations",
        Count,
        "ConcurrentLimitLayer::new",
    ),
    f("layers.retry", Layer, "RetryLayer"),
    f("layers.retry.max_times", Count, "with_max_times"),
    f("layers.retry.jitter", Switch, "with_jitter"),
    f("layers.retry.min_delay", Duration, "with_min_delay"),
    f("layers.retry.max_delay", Duration, "with_max_delay"),
    f("layers.retry.factor", Number, "with_factor"),
    f("layers.timeout", Layer, "TimeoutLayer"),
    f("layers.timeout.op", Duration, "with_timeout"),
    f("layers.timeout.io", Duration, "with_io_timeout"),
    f("layers.tail_cut", Layer, "TailCutLayer"),
    f("layers.tail_cut.percentile", Count, "percentile"),
    f("layers.tail_cut.safety_factor", Number, "safety_factor"),
    f("layers.tail_cut.min_samples", Count, "min_samples"),
    f("layers.tail_cut.min_deadline", Duration, "min_deadline"),
    f("layers.tail_cut.max_deadline", Duration, "max_deadline"),
    f("layers.tail_cut.window", Duration, "window"),
    f("layers.aimd", Layer, "AimdLayer"),
    f("layers.aimd.max_rate", Number, "max_rate"),
    f("layers.aimd.min_rate", Number, "min_rate"),
    f(
        "layers.aimd.additive_increment",
        Number,
        "additive_increment",
    ),
    f("layers.aimd.burst", Count, "burst"),
    f("layers.throttle", Layer, "ThrottleLayer"),
    f("layers.throttle.bandwidth", Size, "bandwidth"),
    f("layers.throttle.burst", Size, "burst"),
    f("layers.cache", Layer, "CacheLayer"),
    f("layers.cache.memory", Size, "memory"),
    f("read.chunk", Size, "read_with().chunk()"),
    f("read.concurrent", Count, "read_with().concurrent()"),
    f("read.gap", Size, "read_with().gap()"),
    f("write.chunk", Size, "writer_with().chunk()"),
    f("write.concurrent", Count, "writer_with().concurrent()"),
    f("list.limit", Count, "lister_with().limit()"),
    f(
        "http.version",
        Choice(&["auto", "h1", "h2"]),
        "ReqwestTransport",
    ),
    f("http.keep_alive", Switch, "ReqwestTransport"),
    hidden("http.proxy", Text, "reqwest::Proxy"),
    hidden("http.ca_cert", Text, "add_root_certificate"),
    hidden("http.insecure", Switch, "danger_accept_invalid_certs"),
];

/// The field at `path`.
pub(crate) fn field(path: &str) -> Option<&'static Field> {
    FIELDS.iter().find(|f| f.path == path)
}

/// The paths `--set` accepts: `url`, `options.KEY` (any key of the service), then every field.
pub fn set_paths() -> impl Iterator<Item = &'static str> {
    ["url", "options.KEY"]
        .into_iter()
        .chain(FIELDS.iter().map(|f| f.path))
}

/// The editable fields by section (`layers`, `read`, `write`, `http`), in `FIELDS` order.
pub fn sections() -> Vec<(&'static str, Vec<&'static Field>)> {
    let mut out: Vec<(&'static str, Vec<&'static Field>)> = Vec::new();
    for f in FIELDS.iter().filter(|f| f.editable) {
        let section = f.path.split('.').next().unwrap_or_default();
        match out.last_mut() {
            Some((s, fields)) if *s == section => fields.push(f),
            _ => out.push((section, vec![f])),
        }
    }
    out
}

/// The layer `path` is a parameter of (`layers.retry.jitter` → `layers.retry`); `None` for a
/// layer itself and for anything outside `layers`.
pub fn parent_layer(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("layers.")?;
    let (name, _) = rest.split_once('.')?;
    Some(&path[..7 + name.len()])
}

/// The layer `path` belongs to, the layer itself included (`layers.retry` → `layers.retry`).
pub(crate) fn layer_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("layers.")?;
    let name = rest.split('.').next()?;
    Some(&path[..7 + name.len()])
}

/// The value of `path` in `s` as text: `on`/`off` for layers and switches, the value as
/// `--set` takes it otherwise (`50ms`, `8MiB`, `2`), `""` when unset.
pub fn value_of(s: &OperatorSpec, path: &str) -> String {
    let values = super::diff::values(s);
    let raw = values.get(path);
    let kind = field(path).map(|f| f.kind);
    let on = |b: bool| if b { "on" } else { "off" }.to_owned();
    match (kind, raw) {
        (Some(Layer), r) => on(r.is_some()),
        (Some(Switch), r) => on(r.is_some_and(|v| v == "true")),
        (_, None) => String::new(),
        (Some(Number), Some(v)) => v
            .parse::<f64>()
            .map_or_else(|_| v.clone(), |n| n.to_string()),
        (_, Some(v)) => v.trim_matches('"').to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_paths_are_url_options_and_every_field() {
        let paths: Vec<&str> = set_paths().collect();
        assert_eq!(paths[..2], ["url", "options.KEY"]);
        assert_eq!(paths.len(), FIELDS.len() + 2);
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), paths.len(), "a path is listed twice");
    }

    #[test]
    fn every_field_is_settable_and_reads_back() {
        for f in FIELDS {
            let mut s = OperatorSpec::from_url("s3://bucket");
            let v = match f.kind {
                Layer | Switch => "on",
                Count if f.path == "layers.tail_cut.percentile" => "95",
                Count => "7",
                Number => "1.5",
                Size => "8MiB",
                Duration if f.path == "layers.retry.max_delay" => "30s",
                Duration => "250ms",
                Choice(c) => c[c.len() - 1],
                Text if f.path == "http.proxy" => "http://127.0.0.1:3128",
                Text => "ca.pem",
            };
            // A layer's parameters need the layer, and some layers a parameter to be valid.
            let mut edits = vec![(f.path.to_owned(), v.to_owned())];
            if let Some(l) = parent_layer(f.path) {
                edits.insert(0, (l.to_owned(), "on".to_owned()));
            }
            if f.path == "layers.concurrent_limit" {
                edits.push(("layers.concurrent_limit.http".into(), "4".into()));
            }
            if f.path == "layers.tail_cut.min_deadline" {
                edits.push(("layers.tail_cut.max_deadline".into(), "1s".into()));
            }
            if f.path == "layers.throttle.burst" {
                edits.push(("layers.throttle.bandwidth".into(), "16MiB".into()));
            }
            s.apply_edits(&edits)
                .unwrap_or_else(|e| panic!("{}={v}: {}", f.path, e.message));
            assert_eq!(value_of(&s, f.path), v, "{}", f.path);
        }
    }

    #[test]
    fn defaults_read_as_the_app_shows_them() {
        let s = OperatorSpec::from_url("memory://");
        assert_eq!(value_of(&s, "layers.retry"), "on");
        assert_eq!(value_of(&s, "layers.cache"), "off");
        assert_eq!(value_of(&s, "layers.cache.memory"), "");
        assert_eq!(value_of(&s, "http.keep_alive"), "on");
        assert_eq!(value_of(&s, "http.insecure"), "off");
        assert_eq!(value_of(&s, "http.version"), "auto");
        assert_eq!(value_of(&s, "read.concurrent"), "");
    }

    #[test]
    fn layers_and_their_parameters() {
        assert_eq!(parent_layer("layers.retry.jitter"), Some("layers.retry"));
        assert_eq!(parent_layer("layers.retry"), None);
        assert_eq!(parent_layer("read.gap"), None);
        assert_eq!(layer_path("layers.retry"), Some("layers.retry"));
        assert_eq!(layer_path("layers.retry.jitter"), Some("layers.retry"));
        assert_eq!(layer_path("read.gap"), None);
    }

    #[test]
    fn sections_hold_the_editable_fields_in_order() {
        let s = sections();
        let names: Vec<&str> = s.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["layers", "read", "write", "list", "http"]);
        assert!(s.iter().flat_map(|(_, f)| f).all(|f| f.editable));
        assert!(
            s.iter()
                .flat_map(|(_, f)| f)
                .all(|f| f.path != "http.proxy")
        );
    }
}
