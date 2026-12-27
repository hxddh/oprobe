//! OpenDAL's string configuration (`layers=timeout,retry`, `layer.retry.max_times=5`) in the
//! words of `op.toml`: what [`crate::Config::declare_uri`] writes to the file.

use opendal_core::OperatorUri;

/// A layer oprobe has too: its name in both, and per option OpenDAL's name, ours, and
/// OpenDAL's default (`None`: required, or off when absent). An option left out of the
/// configuration is OpenDAL's default, which is not always `op.toml`'s.
type Known = (
    &'static str,
    &'static [(&'static str, &'static str, Option<&'static str>)],
);

const KNOWN: &[Known] = &[
    (
        "retry",
        &[
            ("max_times", "max_times", Some("3")),
            ("jitter", "jitter", Some("false")),
            ("min_delay", "min_delay", Some("1s")),
            ("max_delay", "max_delay", Some("60s")),
            ("factor", "factor", Some("2")),
        ],
    ),
    (
        "timeout",
        &[
            ("timeout", "op", Some("60s")),
            ("io_timeout", "io", Some("10s")),
        ],
    ),
    (
        "concurrent_limit",
        &[
            ("permits", "operations", None),
            ("http_permits", "http", None),
        ],
    ),
    (
        "tail_cut",
        &[
            ("percentile", "percentile", Some("95")),
            ("safety_factor", "safety_factor", Some("1.3")),
            ("min_samples", "min_samples", Some("200")),
            ("min_deadline", "min_deadline", Some("500ms")),
            ("max_deadline", "max_deadline", Some("30s")),
            ("window", "window", Some("60s")),
        ],
    ),
    (
        "aimd",
        &[
            ("max_rate", "max_rate", Some("5000")),
            ("min_rate", "min_rate", Some("1")),
            ("additive_increment", "additive_increment", Some("300")),
            ("burst", "burst", Some("100")),
        ],
    ),
    (
        "throttle",
        &[("bandwidth", "bandwidth", None), ("burst", "burst", None)],
    ),
];

/// Layers that change neither which requests are sent nor when: nothing to declare.
const OBSERVERS: &[&str] = &["oprobe_trace", "logging", "tracing", "mime_guess"];

/// The settings `uri` builds its operator with. Only `layers` and `layer.*` are read: the
/// service's own options hold credentials. What oprobe does not have (a `hedge` layer, a
/// limiter's `read_permits`) keeps a path of its own, so the replay says it was left out.
pub fn from_uri(uri: &OperatorUri) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let listed = uri.option("layers").unwrap_or_default();
    for name in listed.split(',').map(|n| n.trim().to_ascii_lowercase()) {
        if name.is_empty() || OBSERVERS.contains(&name.as_str()) {
            continue;
        }
        let Some((_, options)) = KNOWN.iter().find(|(n, _)| *n == name) else {
            out.push((format!("layers.{name}"), "on".to_owned()));
            continue;
        };
        for (theirs, ours, default) in *options {
            let given = uri.option(&format!("layer.{name}.{theirs}"));
            if let Some(v) = given.or(*default) {
                out.push((format!("layers.{name}.{ours}"), v.to_owned()));
            }
        }
        let prefix = format!("layer.{name}.");
        let mut other: Vec<_> = (uri.options().iter())
            .filter_map(|(k, v)| Some((k.strip_prefix(&prefix)?, v)))
            .filter(|(k, _)| !options.iter().any(|(theirs, ..)| theirs == k))
            .collect();
        other.sort();
        out.extend((other.into_iter()).map(|(k, v)| (format!("layers.{name}.{k}"), v.clone())));
    }
    if out.is_empty() {
        // Said: this operator has no layer of its own.
        out.push(("layers.retry".to_owned(), "off".to_owned()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendal_core::IntoOperatorUri as _;

    fn said(uri: &str) -> Vec<String> {
        (from_uri(&uri.into_operator_uri().unwrap()).into_iter())
            .map(|(k, v)| format!("{k}={v}"))
            .collect()
    }

    #[test]
    fn an_option_left_out_is_opendals_default() {
        assert_eq!(
            said(
                "s3://b?layers=oprobe_trace,Timeout, retry&layer.retry.max_times=5&layer.timeout.io_timeout=3s"
            ),
            [
                "layers.timeout.op=60s",
                "layers.timeout.io=3s",
                "layers.retry.max_times=5",
                "layers.retry.jitter=false",
                "layers.retry.min_delay=1s",
                "layers.retry.max_delay=60s",
                "layers.retry.factor=2",
            ]
        );
    }

    #[test]
    fn no_layers_is_said_and_a_layer_outside_the_list_is_not_there() {
        assert_eq!(
            said("s3://b?layer.retry.max_times=5"),
            ["layers.retry=off"]
        );
    }

    #[test]
    fn what_oprobe_does_not_have_is_named_and_nothing_of_the_service_is() {
        let got = said(
            "s3://b?secret_access_key=shh&layers=hedge,concurrent_limit&layer.concurrent_limit.permits=8&layer.concurrent_limit.http_permits=4&layer.concurrent_limit.read_permits=2",
        );
        assert_eq!(
            got,
            [
                "layers.hedge=on",
                "layers.concurrent_limit.operations=8",
                "layers.concurrent_limit.http=4",
                "layers.concurrent_limit.read_permits=2",
            ]
        );
    }
}
