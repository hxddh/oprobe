//! The finding-code catalog (design v6 §8): what every finding code means, why it happens,
//! and its one remedy. It documents exactly the codes the findings engine can emit
//! ([`crate::analysis::findings::CODES`]: the twelve remedy codes plus `errors` and
//! `invalid_run`); a test also scans the engine's source for code literals. Lookups accept `-`
//! and `_` interchangeably.

use crate::analysis::diagnosis::Severity;
#[cfg(test)]
use crate::model::Remedy;

/// Documentation of one finding code.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FindingDoc {
    /// Stable code as it appears in `report.findings[].code`.
    pub code: &'static str,
    pub title: &'static str,
    /// Severity the engine usually assigns.
    pub typical_severity: Severity,
    /// What the finding means.
    pub meaning: &'static str,
    /// Typical causes, most common first.
    pub causes: &'static [&'static str],
    /// The one remedy ([`crate::analysis::findings::remedy`]).
    pub remedy: Remedy,
}

// `title`, `meaning` and `causes` document the code; the catalog tests read them.
#[cfg_attr(not(test), allow(dead_code))]
struct Entry {
    code: &'static str,
    title: &'static str,
    severity: Severity,
    meaning: &'static str,
    causes: &'static [&'static str],
}

const ENTRIES: &[Entry] = &[
    Entry {
        code: "throttling",
        title: "The service throttles above a number of requests in flight",
        severity: Severity::Critical,
        meaning: "The service answered 429/503 and the rejections follow the requests in flight (the limit model is in the report's capacity section). OpenDAL's default retry then waits a full second per rejection. A service that rejects nothing but serves only so many requests at once and queues the rest is the same limit: the time to first byte grows with the requests in flight (a warning, only when the run varied its load enough to show it, the wait stands clear of the client's own scheduling lag and the client's CPU had room; or when an open loop fell behind it). For that form the cap is advice, not a change to prove: it moves the wait from the service's queue to the client's and shortens no operation.",
        causes: &[
            "more concurrent requests than a bucket, prefix or gateway accepts",
            "several operators or processes sharing one limit",
            "a service or gateway that queues requests beyond its workers instead of rejecting them",
        ],
    },
    Entry {
        code: "rate_limit",
        title: "The service limits the request rate",
        severity: Severity::Critical,
        meaning: "The rejections follow the request rate (a token bucket), not the requests in flight: fewer workers alone do not help unless they lower the rate.",
        causes: &[
            "a request-rate quota on the account, bucket or prefix",
            "a rate that changes over time (partition scaling)",
        ],
    },
    Entry {
        code: "key_limit",
        title: "Hot keys exceed a per-key limit",
        severity: Severity::Critical,
        meaning: "A few keys or prefixes take most of the requests and are throttled while the other keys are served.",
        causes: &[
            "a skewed (zipf) access pattern",
            "every writer or reader using one prefix",
        ],
    },
    Entry {
        code: "bandwidth_cap",
        title: "Every stream shares one bandwidth cap",
        severity: Severity::Warning,
        meaning: "The aggregate throughput is flat while a stream's rate falls as more streams run beside it: a shared cap (a NIC, proxy, endpoint or bucket limit), on the response bodies or on the request bodies (a saturated uplink: its slow uploads are the cap's doing, not hung requests). The remedy is `layers.throttle.bandwidth` (sized by prove) when the cap is on the request bodies (a capped uplink); on the response bodies the cap is not a layer, whatever else the workload does.",
        causes: &[
            "a network link, NAT gateway or proxy at its capacity",
            "an uplink narrower than the downlink (uploads from an office, a home or a metered egress)",
            "a provider's per-bucket or per-connection bandwidth limit",
        ],
    },
    Entry {
        code: "tail_stragglers",
        title: "A few requests wait far longer for the first byte",
        severity: Severity::Warning,
        meaning: "A small share of requests waits much longer for the server's first byte than their peers; a replay of the requests through TailCutLayer's rule shows the cut would shorten the tail. When the slow requests are those of a few objects, slow each time they are asked for, the objects are slow, not the attempts: the finding says so and names no layer.",
        causes: &[
            "a slow or overloaded storage node",
            "server-side garbage collection or cold metadata",
        ],
    },
    Entry {
        code: "hung_requests",
        title: "Requests hang far beyond the median",
        severity: Severity::Warning,
        meaning: "Some requests took seconds and twenty times the median request or more, or were still waiting when a timeout that long cut them: a shorter I/O timeout retries them instead of waiting. (A timeout near what a request takes cut requests the service was still answering: that is `errors`, and the remedy is a longer one.) A long body or upload is hung only when it also moved far slower than the others: a large object that moves at the usual rate is slow, not stuck.",
        causes: &[
            "a stalled connection or a lost response",
            "a server that accepts a request and never answers",
        ],
    },
    Entry {
        code: "small_ranges",
        title: "Reads are many small ranges, or one serial stream",
        severity: Severity::Warning,
        meaning: "Either each read is several small range requests that each pay a round trip (coalesce them with `read.gap`), each read fetches its ranges one after another (fetch them at once with `read.concurrent`), or each large read streams through one request at one stream's rate (it spends more of its time on the body than waiting for the first byte: split it with `read.concurrent`).",
        causes: &[
            "columnar formats reading many column chunks (parquet, ORC)",
            "large objects read without a chunked concurrent reader",
        ],
    },
    Entry {
        code: "slow_multipart",
        title: "Multipart parts upload one after another",
        severity: Severity::Warning,
        meaning: "Multipart writes upload several parts sequentially (`write.concurrent` is 1), so a write takes the sum of its parts; or large writes go up as one PUT, on one stream (`write.chunk` unset), so a link that limits each stream limits the write.",
        causes: &[
            "the writer's default concurrency of one",
            "a large object written in one call with no part size",
        ],
    },
    Entry {
        code: "metadata_cost",
        title: "Requests that carry no data cost the operations time",
        severity: Severity::Warning,
        meaning: "Listings walk more pages than the service needs (`list.limit` below the service's own page, and every page is a request), or reads stat each object before they read it (a HEAD before the GET: skipping it is the application's, not a layer).",
        causes: &[
            "a small page size copied from a paging UI",
            "a reader that asks for the length before it reads a footer",
        ],
    },
    Entry {
        code: "repeated_reads",
        title: "The same bytes are read again and again",
        severity: Severity::Info,
        meaning: "Replaying the reads through an in-memory cache saves a large share of the read requests, and a good part of the bytes read had been read before (judged only on real objects or a stated skew, never on a generated uniform dataset).",
        causes: &["hot objects (metadata, footers, small lookups) re-read by every task"],
    },
    Entry {
        code: "serial_reads",
        title: "A unit of work reads one thing after another",
        severity: Severity::Warning,
        meaning: "The application labels its units of work (`oprobe_trace::label`), and in each unit several reads were sent only after another had ended. The unit takes the sum of their round trips; those that do not need each other's result could run at once. The order is observed, the reason for it is not: a read that needs what the one before it returned has to wait. No layer changes it, the application's code does.",
        causes: &[
            "a loop that awaits each read before it sends the next",
            "column chunks or partitions fetched one by one",
            "reads that truly depend on one another (an index, then what it points to)",
        ],
    },
    Entry {
        code: "cold_connections",
        title: "Connection setup takes a large share of request time",
        severity: Severity::Warning,
        meaning: "Requests open new connections (DNS, TCP, TLS), warmup included: keep-alive is off, HTTP/1.1 needs one connection per request in flight, or the service closes the connections the client keeps alive (then the remedy is on the service's side, not a layer).",
        causes: &[
            "keep-alive switched off",
            "the service or a proxy closes connections after each response (`Connection: close`)",
            "response bodies not drained, so connections are not reused",
            "HTTP/1.1 with many requests in flight",
        ],
    },
    Entry {
        code: "client_bound",
        title: "The client, not the service, sets the pace",
        severity: Severity::Warning,
        meaning: "One of three: the load generator's CPU was busy, its scheduler lagged by more than a tenth of the run's median request (and more than 5 ms), or an open-loop schedule fell behind; the finding says which, and what the CPU had left. A saturated client's latency and throughput understate the service: findings that read the requests' timing stand only when their delay dwarfs the lag (twice it for a typical request, ten times for one request's extreme), and counts (failures, throttled responses, pages, connections) always stand. A lag with the CPU idle is a caveat under the other findings, not their lead: something beside the run held the client's threads. When the arrivals queue behind the workers while the CPU has room, nothing is filtered, and the workers (`-c`) are the bound only if the service answered as fast with all of them in flight; a service whose time to first byte grew with them is at its capacity (`throttling`), and a run that cannot tell says so.",
        causes: &[
            "too few cores for the concurrency",
            "an open-loop `--rate` above what the workers (`-c`) carry, on a service with room",
            "per-operation client work (checksums, decoding)",
            "another process on the machine, or a blocking call on the client's runtime (the lag with the CPU idle)",
        ],
    },
    Entry {
        code: "errors",
        title: "Requests or operations failed",
        severity: Severity::Warning,
        meaning: "Operations failed for reasons other than throttling, or requests failed with a 5xx (including 503s that follow no load pattern) or a lost connection and retries absorbed them. When retries recovered the failures (every operation, or all but a few that ran out of attempts on the same 5xx or lost connections), the time goes to the retry backoff (OpenDAL waits a full second first): the remedy is a shorter first backoff with jitter, `layers.retry.min_delay` sized by prove; not when the failures came together in time (an outage), which a short backoff would not outlast. An object that does not exist is an answer to a `stat` and never a failure; asked for by a read, it is a failed operation in a run oprobe drives, and the finding says that the objects are not there; in an application's trace it is an answer too (a cache's miss), counted apart. A production trace that does not link its retries cannot tell a failed attempt from a failed operation: add `.with_notify(handle.retry_notify())`. Writes that OpenDAL's ThrottleLayer refuses because they are larger than `layers.throttle.burst` fail as rate-limited with no 429/503 from the service: raise the burst. Requests that the operator's own TimeoutLayer cut while the service was still answering fail as `timeout` or are sent again: raise `layers.timeout.io` (or `layers.timeout.op`, whichever is shorter), sized by prove when the run can be judged. Transient failures that reach the application because the operator has no RetryLayer, or its attempts ran out, name `layers.retry` or `layers.retry.max_times`, and are proved on how many operations fail. Other failures that reach the application are not a layer: fix their cause.",
        causes: &[
            "missing permissions or wrong credentials",
            "objects or buckets that do not exist",
            "an unhealthy service or a noisy neighbour",
            "`layers.throttle.burst` below the size of a write",
            "`layers.timeout.io` or `layers.timeout.op` below what the service takes",
        ],
    },
    Entry {
        code: "invalid_run",
        title: "The run cannot be judged on performance",
        severity: Severity::Warning,
        meaning: "No operation completed, more operations failed (for reasons other than throttling) than 1 % of them, or the window is shorter than the warmup. Performance findings are suppressed; throttling and errors are kept, and lead when a retry would end them.",
        causes: &[
            "wrong credentials or endpoint",
            "a window too short for the workload",
        ],
    },
];

#[cfg(test)]
fn norm(code: &str) -> String {
    code.trim().to_ascii_lowercase().replace('-', "_")
}

#[cfg(test)]
fn doc(e: &Entry) -> FindingDoc {
    FindingDoc {
        code: e.code,
        title: e.title,
        typical_severity: e.severity,
        meaning: e.meaning,
        causes: e.causes,
        remedy: crate::analysis::findings::remedy(e.code, None),
    }
}

/// Every documented finding code, in catalog order.
#[cfg(test)]
pub(crate) fn all() -> Vec<FindingDoc> {
    ENTRIES.iter().map(doc).collect()
}

/// The codes, in catalog order.
pub fn codes() -> Vec<&'static str> {
    ENTRIES.iter().map(|e| e.code).collect()
}

/// Look up a finding code (`-` and `_` are interchangeable, case-insensitive).
#[cfg(test)]
pub(crate) fn get(code: &str) -> Option<FindingDoc> {
    let n = norm(code);
    ENTRIES.iter().find(|e| norm(e.code) == n).map(doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Every `code: "…"` literal of the findings engine (outside its tests).
    fn scanned_codes() -> BTreeSet<String> {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/analysis/findings.rs");
        let src = std::fs::read_to_string(path).unwrap();
        let src = &src[..src.find("#[cfg(test)]").unwrap_or(src.len())];
        let mut out = BTreeSet::new();
        for (i, _) in src.match_indices("code: \"") {
            let rest = &src[i + 7..];
            out.insert(rest[..rest.find('"').unwrap()].to_owned());
        }
        out
    }

    #[test]
    fn catalog_lists_exactly_the_codes_the_engine_emits() {
        let catalog: BTreeSet<&str> = codes().into_iter().collect();
        let engine: BTreeSet<&str> = crate::analysis::findings::CODES.iter().copied().collect();
        assert_eq!(catalog, engine, "catalog vs findings::CODES");
        let scanned = scanned_codes();
        assert!(scanned.len() >= 10, "scan found too few codes: {scanned:?}");
        for c in &scanned {
            assert!(
                engine.contains(c.as_str()),
                "the engine emits `{c}`, which is not documented"
            );
        }
        // The design's table: the twelve remedy codes plus `errors` and `invalid_run`.
        assert_eq!(engine.len(), 15);
    }

    #[test]
    fn catalog_is_unique_and_names_remedies() {
        let mut seen = BTreeSet::new();
        for d in all() {
            assert!(seen.insert(norm(d.code)), "duplicate {}", d.code);
            assert!(!d.meaning.is_empty() && !d.causes.is_empty());
            assert!(!d.remedy.text.is_empty());
        }
        assert_eq!(get("TAIL-STRAGGLERS").unwrap().code, "tail_stragglers");
        assert_eq!(
            get("throttling").unwrap().remedy.path.as_deref(),
            Some("layers.concurrent_limit.http")
        );
        assert!(get("key_limit").unwrap().remedy.path.is_none());
        assert!(get("client_queue").is_none());
    }
}
