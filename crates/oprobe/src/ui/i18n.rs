//! The app's words in English and 简体中文 (design v6 D2): the one message catalog of oprobe.
//! The app follows the system's language; a setting in the app overrides it
//! ([`crate::ui::store::Store::set_lang`]). Numbers, units, codes, operator paths and the
//! text the core writes (a finding's cause and evidence) stay as they are; finding titles are
//! translated here by code.

use std::cell::Cell;
use std::fmt::Display;
use std::sync::atomic::{AtomicU8, Ordering};

/// A language of the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    Zh,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Zh => "zh-CN",
        }
    }

    /// A locale tag or language name: `zh`, `zh-CN`, `zh_CN.UTF-8`, `zh-Hans` → 中文; `en…` →
    /// English; anything else is not one of the app's languages.
    pub fn parse(tag: &str) -> Option<Lang> {
        let t = tag.trim().to_ascii_lowercase().replace('_', "-");
        if t.starts_with("zh") {
            // Traditional Chinese too (zh-Hant, zh-TW, zh-HK, zh-MO): the Simplified catalog is
            // readable and complete, where English is neither the reader's language nor its
            // script (design v11 §9.5).
            Some(Lang::Zh)
        } else if t.starts_with("en") {
            Some(Lang::En)
        } else {
            None
        }
    }
}

static GLOBAL: AtomicU8 = AtomicU8::new(0);

thread_local! {
    static OVERRIDE: Cell<Option<Lang>> = const { Cell::new(None) };
}

/// Set the process-wide UI language so off-thread workers (`jobs::off_thread`, `plan_view`)
/// format strings in the user's selected language.
pub fn set_global(l: Lang) {
    GLOBAL.store(
        match l {
            Lang::En => 0,
            Lang::Zh => 1,
        },
        Ordering::Relaxed,
    );
    OVERRIDE.with(|c| c.set(None));
}

static MAC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    static MAC_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether the app's words are macOS's (拷贝 for copy, ⌘ for the modifier), process-wide:
/// set once the app knows its platform.
pub fn set_global_mac(mac: bool) {
    MAC.store(mac, Ordering::Relaxed);
}

/// [`set_global_mac`] on the calling thread only (unit tests).
pub fn set_mac(mac: bool) {
    MAC_OVERRIDE.with(|c| c.set(Some(mac)));
}

fn mac() -> bool {
    MAC_OVERRIDE.with(|c| c.get().unwrap_or_else(|| MAC.load(Ordering::Relaxed)))
}

/// Override [`tr`] on the calling thread (used by parallel unit tests and local scopes).
pub fn set(l: Lang) {
    OVERRIDE.with(|c| c.set(Some(l)));
}

pub fn current() -> Lang {
    OVERRIDE.with(|c| {
        c.get()
            .unwrap_or_else(|| match GLOBAL.load(Ordering::Relaxed) {
                1 => Lang::Zh,
                _ => Lang::En,
            })
    })
}

/// The system's language: the platform's preferred languages and locale, else the locale
/// variables (a terminal), else English.
pub fn system() -> Lang {
    let platform = nsh_core::prelude::locale_settings()
        .languages
        .iter()
        .find_map(|l| Lang::parse(l.as_str()))
        .or_else(|| Lang::parse(nsh_core::prelude::locale().as_str()))
        .filter(|l| *l != Lang::En);
    platform
        .or_else(|| {
            ["LC_ALL", "LC_MESSAGES", "LANG"]
                .iter()
                .filter_map(|k| std::env::var(k).ok())
                .find(|v| !v.is_empty())
                .and_then(|v| Lang::parse(&v))
        })
        .unwrap_or(Lang::En)
}

/// `key` in the current language (English, then the key itself, when missing).
pub fn tr(key: &'static str) -> &'static str {
    tr_dyn(key).unwrap_or(key)
}

/// One of core's sentences (advice, a warning, a difference) in the app's language.
pub fn core_text(text: &str) -> String {
    match current() {
        Lang::Zh => super::core_zh::zh(text),
        Lang::En => text.to_owned(),
    }
}

/// A key made at run time (`verdict.ok`, `finding.throttling`): `None` when the catalog has
/// no entry in either language.
pub fn tr_dyn(key: &str) -> Option<&'static str> {
    find(current(), key).or_else(|| find(Lang::En, key))
}

/// The name of an operation's or a request's stage.
pub fn stage(key: &str) -> String {
    tr_dyn(&format!("stage.{key}"))
        .map(str::to_owned)
        .unwrap_or_else(|| key.to_owned())
}

/// `key` with each `{}` filled by the next of `args`.
pub fn trf(key: &'static str, args: &[&dyn Display]) -> String {
    let mut out = String::new();
    let mut rest = tr(key);
    for a in args {
        match rest.split_once("{}") {
            Some((head, tail)) => {
                out.push_str(head);
                out.push_str(&a.to_string());
                rest = tail;
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

/// The title of a finding by its code (the code in words when the catalog has none).
pub fn finding_title(code: &str) -> String {
    tr_dyn(&format!("finding.{code}"))
        .map(str::to_owned)
        .unwrap_or_else(|| code.replace('_', " "))
}

fn find(l: Lang, key: &str) -> Option<&'static str> {
    type Index = std::collections::HashMap<&'static str, &'static str>;
    static INDEX: std::sync::OnceLock<[Index; 4]> = std::sync::OnceLock::new();
    // A page looks up hundreds of strings, and each lookup scanned the ~600 entries (keys are
    // unique: a test checks it).
    let [en, zh, en_mac, zh_mac] = INDEX.get_or_init(|| {
        [
            EN.iter().copied().collect(),
            ZH.iter().copied().collect(),
            EN_MAC.iter().copied().collect(),
            ZH_MAC.iter().copied().collect(),
        ]
    });
    let (base, on_mac) = match l {
        Lang::En => (en, en_mac),
        Lang::Zh => (zh, zh_mac),
    };
    mac()
        .then(|| on_mac.get(key))
        .flatten()
        .or_else(|| base.get(key))
        .copied()
}

/// What macOS says otherwise, in English: its modifier key.
static EN_MAC: &[(&str, &str)] = &[(
    "compare.none_hint",
    "Hold ⌘ and click runs in the sidebar, or run several operators at once.",
)];

/// What macOS says otherwise, in Chinese: 拷贝 for copy (elsewhere 复制), its modifier key.
static ZH_MAC: &[(&str, &str)] = &[
    ("setup.copy", "拷贝命令"),
    ("menu.copy_id", "拷贝运行 ID"),
    ("menu.copy_command", "拷贝命令"),
    ("menu.copy", "拷贝"),
    ("operator.copy_rust", "拷贝 Rust"),
    ("operator.copy_toml", "拷贝 TOML"),
    ("operator.copy_options", "拷贝 OpenDAL 选项"),
    ("app.copied", "已拷贝"),
    ("app.copy_failed", "未能拷贝：剪贴板拒绝了写入。"),
    (
        "compare.none_hint",
        "在边栏中按住 ⌘ 点选运行，或一次运行多个 Operator。",
    ),
];

static EN: &[(&str, &str)] = &[
    ("plot.read_written", "read + written"),
    ("timeline.throughput", "Throughput"),
    ("timeline.problems", "Problems per second"),
    ("conn.dialed_of", "{} during warm-up · {} in the window"),
    ("conn.dialed_window", "{} in the window"),
    ("conn.min_rtt", "Round trip, minimum (kernel)"),
    (
        "conn.rtt_inflated",
        "The smoothed round trip includes the server's delay and delayed acknowledgements; the minimum is the network's.",
    ),
    ("slice.cold", "first read"),
    ("slice.warm", "re-read"),
    ("compare.p99", "p99 over time"),
    ("compare.requests", "Requests per second"),
    ("compare.apis", "Requests by API"),
    ("compare.ttfb_p99", "TTFB p99"),
    ("compare.requests_of", "{} requests"),
    ("compare.requests_per_s", "Requests/s"),
    ("compare.failed", "Failed ops/s"),
    ("compare.retries", "Retries/s"),
    ("compare.throttled_count", "Throttled responses/s"),
    ("ev.affected_apis_count", "APIs affected"),
    ("ev.p50_ms", "Operation p50"),
    ("ev.p99_ms", "Operation p99"),
    ("ev.replayed_p99_ms", "p99 with the remedy (replayed)"),
    ("ev.typical_ttfb_ms", "Typical time to first byte"),
    ("ev.median_request_ms", "Median request"),
    ("ev.slowest_request_ms", "Slowest request"),
    ("ev.straggler_ratio", "Stragglers"),
    ("ev.straggler_ttfb_ms", "Straggler wait (p50)"),
    ("ev.time_cost_ratio", "Share of the time it costs"),
    ("ev.throttled_request_ratio", "Throttled requests"),
    ("ev.throttled_op_ratio", "Throttled operations"),
    ("ev.error_ratio", "Failed operations"),
    ("ev.p99_to_p50_ratio", "p99 / p50"),
    ("ev.overread_ratio", "Over-read"),
    ("ev.ttfb_ratio", "Time waiting for the first byte"),
    ("ev.retry_ratio", "Time in retry backoff"),
    ("ev.queue_ratio", "Time queued"),
    ("ev.connect_ratio", "Time connecting"),
    ("ev.body_time_ratio", "Time receiving the body"),
    ("ev.upload_time_ratio", "Time uploading"),
    ("ev.upload_ms_mean", "Mean upload time"),
    ("ev.part_ms_mean", "Mean part request"),
    ("ev.busiest_inflight_count", "Busiest level (in flight)"),
    ("ev.busiest_queue_wait_ms", "Wait in the queue there"),
    ("ev.busiest_ttfb_ms", "Time to first byte there"),
    (
        "ev.ttfb_growth_ratio",
        "Added wait per further request in flight",
    ),
    ("ev.reuse_ratio", "Connection reuse"),
    ("ev.dns_p50_ms", "DNS p50"),
    ("ev.tcp_p50_ms", "TCP connect p50"),
    ("ev.tls_p50_ms", "TLS handshake p50"),
    ("ev.cold_requests_count", "Requests on new connections"),
    ("ev.client_cpu_ratio", "Client CPU"),
    ("ev.sched_lag_p99_ms", "Scheduler lag p99"),
    ("ev.hot_key_share_ratio", "Hottest key's share"),
    ("ev.explains_ratio", "Share it explains"),
    ("ev.stream_bytes_per_s", "Per-stream throughput"),
    ("ev.fitted_bytes_per_s", "Fitted bandwidth"),
    ("ev.typical_transfer_ms", "Typical transfer time"),
    ("ev.fitted_requests_per_s", "Fitted request rate"),
    ("ev.fitted_inflight_count", "Fitted limit (in flight)"),
    ("ev.ceiling_lo_inflight_count", "Clean up to (in flight)"),
    ("ev.ceiling_hi_inflight_count", "Throttled from (in flight)"),
    (
        "ev.peak_inflight_per_op_count",
        "In flight per operation (peak)",
    ),
    ("ev.requests_per_op_mean", "Requests per operation"),
    ("ev.parts_per_op_mean", "Parts per operation"),
    ("ev.ops_per_unit_mean", "Operations per unit"),
    ("ev.round_trips_per_unit_mean", "One after another per unit"),
    (
        "ev.waiting_reads_per_unit_mean",
        "Reads that waited per unit",
    ),
    ("ev.unit_held_up_ratio", "Units one slow operation held up"),
    ("ev.unit_p50_ms", "Unit p50"),
    ("ev.unit_storage_ratio", "Unit time with the storage"),
    ("ev.units_count", "Units"),
    ("ev.inflight_per_op_mean", "In flight per operation"),
    (
        "ev.extra_requests_per_1k_ops_mean",
        "Extra requests per 1 000 ops",
    ),
    (
        "ev.saved_requests_per_1k_ops_mean",
        "Requests saved per 1 000 reads",
    ),
    ("ev.mean_request_bytes", "Mean request size"),
    ("ev.tail_cut_deadline_ms", "Tail-cut deadline"),
    ("ev.accepted_requests_per_s", "Accepted while throttled"),
    ("ev.server_errors_count", "Server errors"),
    ("ev.network_errors_count", "Network errors"),
    ("ev.failed_ops_count", "Failed operations"),
    ("ev.failed_attempts_count", "Failed attempts"),
    ("ev.failed_attempt_ratio", "Failed attempts"),
    ("ev.hung_requests_count", "Hung requests"),
    ("ev.timeouts_count", "Timeouts"),
    ("ev.cut_requests_count", "Requests the timeout cut"),
    ("ev.timeout_ms", "Timeout"),
    ("ev.list_limit_count", "List page size asked for"),
    ("ev.mean_ttfb_ms", "Mean time to first byte"),
    ("ev.pages_per_list_mean", "Pages per list"),
    ("ev.put_ms_mean", "Mean PUT time"),
    ("ev.sched_lag_limit_ms", "Scheduler lag limit"),
    ("ev.single_put_mib_mean", "Mean single PUT (MiB)"),
    ("ev.stat_reads_count", "Reads that stat first"),
    ("ev.stat_time_ratio", "Time spent on the stat"),
    ("ev.throttled_responses_count", "Throttled responses"),
    (
        "ev.rate_limited_failures_count",
        "Failures from the rate limit",
    ),
    ("ev.missed_arrivals_count", "Missed arrivals"),
    ("ev.window_s", "Window"),
    ("app.dismiss", "Dismiss"),
    ("metric.p999", "p99.9"),
    ("metric.errors_of_ops", "Failed ops"),
    ("metric.errors_of_attempts", "Failed attempts"),
    ("metric.throttled_of_requests", "Throttled reqs"),
    (
        "metric.counts",
        "{} operations · {} requests · {} measured · failed per operation, throttled per request",
    ),
    ("trust.title", "Read these numbers with care"),
    (
        "trust.saturated",
        "The client was saturated (CPU {} · scheduling lag p99 {}): server time may include the client's own delay.",
    ),
    (
        "trust.lagged",
        "The client's scheduler lagged (p99 {}) while its CPU had room ({}): something held its threads, and the latencies include that wait.",
    ),
    ("trust.partial", "The run is partial: {}."),
    ("trust.missed", "{} of the open-loop arrivals started late."),
    (
        "trust.few",
        "Only {} operations were measured: the percentiles are rough.",
    ),
    ("profile.requests", "Requests by API"),
    ("profile.retries", "Retries and failures"),
    ("profile.details", "Details"),
    ("profile.setup", "Run setup"),
    ("col.api", "API"),
    ("col.requests", "Requests"),
    ("col.status", "Status"),
    ("col.ttfb", "TTFB p50 / p99"),
    ("col.total_p50_p99", "Total p50 / p99"),
    ("col.bytes", "Down / up"),
    ("col.reused", "Reused"),
    ("col.key", "Key"),
    ("col.share", "Share"),
    ("col.throttled", "Throttled"),
    ("col.p99", "p99"),
    ("retry.retries", "Retries"),
    ("retry.backoff", "Time waiting between attempts"),
    ("retry.throttled", "Throttling responses"),
    ("retry.after", "Longest Retry-After asked"),
    ("retry.mean_wait", "Wait per retry"),
    (
        "retry.past_retry_after",
        "longer than the service asks: the backoff is the cost",
    ),
    ("retry.errors", "Other errors"),
    ("retry.errors_split", "server {} · client {} · network {}"),
    ("retry.failed", "Failed operations"),
    ("retry.absent", "Answered \"not found\""),
    ("retry.classes", "Failure classes"),
    ("retry.unlinked", "Not linked"),
    ("profile.trade_off", "Trade-off"),
    (
        "tradeoff.cache",
        "CacheLayer caches the aligned chunks a read touches: a small range read fetches its whole chunk once, and a change written by another process is seen only after the cached metadata expires (a minute)",
    ),
    (
        "tradeoff.tail_cut",
        "each cut request is sent again: more requests per operation, and more bytes when the cut one had started its body",
    ),
    (
        "tradeoff.concurrent_chunks",
        "each read becomes several range requests: more requests per operation",
    ),
    (
        "retry.unlinked_note",
        "each attempt is an operation and none is counted as a retry: pass handle.retry_notify() to RetryLayer::with_notify",
    ),
    ("details.bytes", "Bytes asked for → moved"),
    ("bytes.read", "Read"),
    ("bytes.write", "Written"),
    ("bytes.wire", "On the wire (in / out)"),
    ("bytes.cache", "Served by the cache"),
    ("bytes.amplification", "Amplification"),
    (
        "bytes.amplification_of",
        "read ×{} · over-read ×{} · write ×{} · {} requests per operation",
    ),
    ("details.hot_keys", "Hottest keys"),
    ("details.sizes", "Object sizes"),
    ("details.prefixes", "Prefixes"),
    ("details.remotes", "Server addresses"),
    ("setup.target", "Target"),
    ("setup.endpoint", "Endpoint"),
    ("setup.workload", "Workload"),
    ("setup.load", "Load"),
    ("setup.open_loop", "open loop, {} operations/s"),
    ("setup.closed_loop", "closed loop, {} workers"),
    ("setup.duration", "Duration"),
    ("setup.duration_of", "{} after {} warm-up"),
    ("setup.dataset", "Dataset"),
    ("setup.mix", "Mix"),
    ("setup.seed", "Seed"),
    ("setup.started", "Started"),
    ("setup.client", "Client"),
    ("setup.kept", "Trace rows kept"),
    ("setup.copy", "Copy command"),
    ("plot.inflight", "Requests in flight"),
    ("plot.peak", "peak per second"),
    (
        "compare.note",
        "Each column is one run: their differences include run-to-run noise. Prove a change to measure it.",
    ),
    ("menu.file", "File"),
    ("menu.edit", "Edit"),
    ("menu.run", "Run"),
    ("menu.view", "View"),
    ("menu.window", "Window"),
    ("menu.help", "Help"),
    ("menu.settings", "Settings…"),
    ("menu.new_run", "New Run…"),
    ("menu.open_file", "Open Run File…"),
    ("menu.copy_id", "Copy Run ID"),
    ("menu.copy_command", "Copy Command"),
    ("menu.reveal_mac", "Show in Finder"),
    ("menu.reveal_windows", "Show in Explorer"),
    ("menu.reveal", "Show in Files"),
    ("menu.run_again", "Run Again"),
    ("menu.stop", "Stop"),
    ("menu.prove", "Prove…"),
    ("menu.compare", "Compare Selected"),
    ("menu.compare_n", "Compare {} Runs"),
    ("menu.compare_with", "Compare With Selected"),
    ("menu.delete", "Delete…"),
    ("menu.open", "Open"),
    ("menu.hide_sidebar", "Hide Sidebar"),
    ("menu.show_sidebar", "Show Sidebar"),
    ("menu.docs", "oprobe Documentation"),
    ("menu.glossary", "Glossary of Terms"),
    ("menu.primary", "Main Menu"),
    ("side.running", "Running"),
    ("runs.blank", " "),
    ("runs.again", "Runs again as"),
    ("settings.title", "Settings"),
    ("settings.language", "Language"),
    ("settings.data", "Runs are stored in"),
    ("dialog.cancel", "Cancel"),
    ("dialog.new_run", "New run"),
    ("dialog.done", "Done"),
    ("delete.title", "Delete runs"),
    ("delete.one", "Delete run {}?"),
    ("delete.many", "Delete {} runs?"),
    (
        "delete.detail",
        "They move to the trash with their trial runs; Undo brings them back.",
    ),
    ("app.failed", "That did not work; see the log"),
    ("time.am", "{} AM"),
    ("time.pm", "{} PM"),
    ("app.lang_auto", "System"),
    ("app.loading", "Loading…"),
    ("app.running", "Running"),
    ("nav.profile", "Profile"),
    ("nav.operator", "Operator"),
    // Runs
    ("runs.new", "New run"),
    ("runs.operator", "Operator"),
    (
        "runs.operator_hint",
        "s3://bucket/prefix, op.toml, a configured name, or lab://demo",
    ),
    (
        "runs.reproduce_on",
        "Name a test bucket of the same service, not the one recorded: the run writes to it.",
    ),
    ("runs.start", "Run"),
    ("runs.stop", "Stop"),
    ("runs.lab", "Lab"),
    ("runs.preset", "Workload"),
    ("runs.duration", "Duration"),
    ("runs.concurrency", "Concurrency"),
    ("runs.existing", "Existing prefix"),
    (
        "runs.existing_hint",
        "optional read-only prefix (nothing written or deleted)",
    ),
    (
        "runs.several",
        "Several operators separated by spaces run one after another on the same workload and open side by side in Compare.",
    ),
    ("runs.live", "Live"),
    ("runs.history", "History · {} runs"),
    ("runs.empty", "No runs yet"),
    ("runs.profile_lab", "Profile the lab…"),
    (
        "runs.empty_hint",
        "Profile the local lab: an S3 with faults, no credentials, in seconds.",
    ),
    ("runs.open", "Open run {}"),
    ("runs.delete", "Delete {}"),
    (
        "runs.need_operator",
        "Enter an operator first: a URL, an op.toml file or lab://demo",
    ),
    (
        "runs.bad_concurrency",
        "Concurrency is a whole number of at least 1",
    ),
    (
        "lab.demo",
        "2.5% slow stragglers; throttling above 40 requests in flight.",
    ),
    ("lab.throttle", "503 SlowDown above 8 requests in flight."),
    (
        "lab.stragglers",
        "3% of requests wait 400 ms before answering.",
    ),
    ("lab.bandwidth", "All responses share 16 MiB/s."),
    ("lab.flaky", "4% server errors and 2% connection resets."),
    ("lab.ratelimit", "503 SlowDown above 100 requests/s."),
    ("phase.idle", "Idle"),
    ("phase.preparing dataset", "Preparing the dataset"),
    ("phase.warming up", "Warming up"),
    ("phase.measuring", "Measuring"),
    ("phase.verifying", "Verifying"),
    ("phase.cleaning up", "Cleaning up"),
    ("phase.cleanup", "Cleaning up test data"),
    ("phase.done", "Done"),
    // Shared vocabulary
    ("metric.goodput", "Goodput"),
    ("metric.bandwidth", "Bandwidth"),
    ("metric.p50", "p50"),
    ("metric.p99", "p99"),
    ("metric.unit_mean", "Time per unit"),
    ("metric.errors", "Errors"),
    ("metric.failed_ops", "Failed operations"),
    ("metric.requests_per_op", "Requests/op"),
    ("metric.bytes_moved", "Bytes moved/byte"),
    ("metric.throttled", "Throttled"),
    (
        "meaning.throttling",
        "The service rejects requests with 429/503 as the requests in flight grow: a concurrency limit.",
    ),
    (
        "meaning.rate_limit",
        "The rejections follow the request rate (a token bucket), not the requests in flight.",
    ),
    (
        "meaning.key_limit",
        "A few keys or prefixes take most of the requests and are throttled.",
    ),
    (
        "meaning.bandwidth_cap",
        "The aggregate throughput is flat while each stream slows as more run: a shared bandwidth cap.",
    ),
    (
        "meaning.tail_stragglers",
        "A few requests wait far longer for the first byte than their peers.",
    ),
    (
        "meaning.hung_requests",
        "Some requests take seconds, twenty times the median or more, or time out.",
    ),
    (
        "meaning.small_ranges",
        "Reads are many small range requests, or large reads stream through one request.",
    ),
    (
        "meaning.slow_multipart",
        "Multipart parts upload one after another, or large writes go up as one PUT.",
    ),
    (
        "meaning.metadata_cost",
        "Listings walk more pages than needed, or reads stat each object first.",
    ),
    (
        "meaning.repeated_reads",
        "A cache would save a large share of the read requests.",
    ),
    (
        "meaning.serial_reads",
        "Each unit of work sends reads only after another has ended. Those that do not need each other's result could run at once.",
    ),
    (
        "meaning.cold_connections",
        "Requests open new connections (DNS, TCP, TLS).",
    ),
    (
        "meaning.client_bound",
        "The client may have set the pace: its CPU was busy, its scheduler lagged, or an open loop fell behind. The evidence says which.",
    ),
    (
        "meaning.errors",
        "Operations or requests failed for reasons other than throttling.",
    ),
    (
        "meaning.invalid_run",
        "The run cannot be judged: performance findings are suppressed.",
    ),
    ("headline.clean", "No finding: the run looks healthy."),
    (
        "headline.unexplained",
        "No finding explains it, but the run was not steady: {}.",
    ),
    ("headline.also", "{}. The run was not steady: {}."),
    (
        "headline.unsteady",
        "from {}s to {}s the median operation took {}, {} in the rest of it",
    ),
    (
        "headline.rising",
        "operations slowed down all along: the median took {} from {}s on, {} early on",
    ),
    (
        "headline.steady",
        "No finding: the run looks healthy. The load was not varied, so it cannot show a limit: Run Again at a higher concurrency to look for one.",
    ),
    ("runs.gone", "{} was deleted outside the app."),
    ("verdict.ok", "OK"),
    ("verdict.review", "Review"),
    ("verdict.attention", "Attention"),
    ("verdict.critical", "Critical"),
    ("severity.info", "Info"),
    ("severity.warning", "Warning"),
    ("severity.critical", "Critical"),
    ("stage.queue", "Queue"),
    ("stage.cache", "Cache"),
    ("stage.connect", "Connect"),
    ("stage.upload", "Upload"),
    ("stage.server", "Server (TTFB)"),
    ("stage.download", "Download"),
    ("stage.retry", "Retry backoff"),
    ("stage.client", "Client"),
    ("req.queue", "queue"),
    ("req.connect", "connect"),
    ("req.send", "send"),
    ("req.ttfb", "TTFB"),
    ("req.body", "body"),
    ("req.stall", "stall"),
    ("req.retry", "retry backoff"),
    ("req.client", "client"),
    // Profile
    ("profile.none", "No run open"),
    (
        "profile.none_hint",
        "Select a run in the sidebar, or start one.",
    ),
    ("profile.measuring", "Measuring"),
    ("profile.measuring_hint", "The run opens here when it ends."),
    ("profile.to_operator", "Open in Operator"),
    ("profile.time", "Where the time went"),
    ("profile.findings", "Findings · {}"),
    (
        "profile.no_findings",
        "Nothing to fix: no layer change is suggested for this run.",
    ),
    ("profile.remedy", "Remedy"),
    ("profile.advice", "Advice"),
    ("profile.try_remedy", "Prove this remedy"),
    ("profile.try_remedy_of", "Prove the remedy of {}"),
    ("profile.slowest", "Slowest operations · request waterfall"),
    (
        "profile.rows_pending",
        "Reading the requests… ranges and the waterfall follow",
    ),
    ("profile.hover", "Point at a request to see its stages"),
    ("profile.timeline", "Timeline"),
    ("profile.latency", "Latency"),
    ("profile.heatmap", "Request latency over time"),
    ("profile.connections", "Connections"),
    ("profile.warnings", "Warnings"),
    ("conn.dialed", "Connections dialed"),
    ("conn.reuse", "Reused connections"),
    (
        "conn.not_observed",
        "not observed (the operator's own HTTP client)",
    ),
    ("conn.protocols", "Protocols"),
    ("conn.peak", "Peak requests in flight"),
    ("conn.dial_failures", "Failed dials"),
    ("conn.proxy", "Proxy"),
    ("conn.proxy_connect", "Proxy CONNECT"),
    ("conn.rtt", "Round trip, smoothed (kernel)"),
    ("conn.retransmitting", "Retransmitting connections"),
    ("conn.retransmitting_of", "{} of {} · {} segments"),
    ("conn.limited", "Sending limited by"),
    (
        "conn.limited_of",
        "receive window {} · send buffer {} of the time",
    ),
    ("conn.delivery", "Delivery rate p50"),
    ("conn.tls_handshakes", "TLS handshakes"),
    (
        "conn.tls_handshakes_of",
        "{} · {} resumed · {} HelloRetryRequest",
    ),
    ("conn.cold_start", "Cold start"),
    (
        "conn.cold_start_of",
        "warm-up dials: connect {} · first operations {}",
    ),
    ("write.path", "Writes"),
    ("write.part_size", "part size {}"),
    ("write.asked", "asked {}"),
    ("write.service", "the service takes {}–{}"),
    ("write.parts", "{} parts of {} on average"),
    ("details.cold_warm", "First read / re-read of a key"),
    ("details.labels", "Labels (what the application was doing)"),
    ("col.errors", "Errors"),
    ("verb.rates", "{}/s · {} MiB/s · {} req/op"),
    ("verb.throttled", "throttled {}"),
    (
        "plot.hot_keys_throttling",
        "Hottest keys · share of all requests, and of all throttling",
    ),
    (
        "plot.hot_keys_requests",
        "Hottest keys · share of all requests",
    ),
    ("plot.new_connections", "new connections"),
    ("plot.cpu_cores", "client CPU (cores)"),
    ("plot.failed_ops", "failed operations"),
    ("profile.await_tree", "Async call stack while in flight"),
    ("sig.streams", "h2 streams open"),
    ("sig.upload_acked", "upload acknowledged at"),
    ("sig.send_buffered", "sent to the kernel at"),
    ("sig.cache_status", "CDN cache"),
    ("sig.region", "region"),
    ("sig.request_id", "request id"),
    ("sig.error", "error"),
    ("sig_val.hedged", "hedged"),
    ("sig_val.incomplete", "incomplete"),
    // Operator
    ("operator.none", "No operator yet"),
    (
        "operator.none_hint",
        "Open a run first: its operator is the one you change and prove.",
    ),
    ("operator.of_run", "The operator of run {}"),
    ("operator.remedies", "Remedies of the findings"),
    (
        "operator.no_remedies",
        "No finding of this run names a layer change.",
    ),
    ("operator.apply", "Prove"),
    ("operator.section.layers", "Layers"),
    ("operator.section.read", "Read"),
    ("operator.section.write", "Write"),
    ("operator.section.list", "List"),
    ("operator.section.http", "HTTP client"),
    ("operator.default", "default"),
    ("operator.changed", "changed"),
    ("operator.remedy_of", "Remedy for {}"),
    ("operator.changes", "Changes"),
    (
        "operator.no_changes",
        "No changes yet: switch a layer or change a value above.",
    ),
    ("operator.diff", "The change as Rust and as op.toml"),
    ("operator.copy_rust", "Copy Rust"),
    ("operator.copy_toml", "Copy TOML"),
    ("operator.copy_options", "Copy OpenDAL options"),
    (
        "operator.copy_options_hint",
        "The layers after the change, as options of Operator::from_uri (OpenDAL 0.60)",
    ),
    ("operator.save_toml", "Save to op.toml"),
    ("operator.saved_toml", "Saved to {}."),
    ("operator.run_saved", "Run With Saved Operator"),
    ("operator.reset", "Reset"),
    ("operator.prove", "Prove"),
    (
        "operator.prove_hint",
        "Trials of this run, A and B interleaved, decide whether a change helps on your objective. A finding's remedy is sized from the run, as `oprobe prove RUN CODE` does; a value you change is proved as you set it.",
    ),
    ("operator.objective", "Objective"),
    ("operator.budget", "Budget"),
    ("operator.prove_run", "Prove"),
    ("operator.reproduce", "Reproduce This Workload"),
    ("wf.warm", "warm"),
    (
        "plot.prove_tail",
        "Latency tail · A (current) and B (changed), every trial",
    ),
    ("plot.served_of_peak", "served, of the most ({})"),
    ("wf.cold", "cold"),
    (
        "operator.reproduce_hint",
        "A production trace has no workload of its own to prove a change on. Reproduce runs one like it (its operation mix, range sizes, hot keys and concurrency) on a test bucket you name, planned first; prove a change on that run.",
    ),
    ("operator.prove_planning", "Planning the proof…"),
    ("case.found", "found"),
    ("case.proving", "proving"),
    ("case.proved", "proved"),
    ("case.not_holding", "not holding"),
    ("case.saved", "saved"),
    ("case.verified", "verified"),
    ("case.observed", "improved in production"),
    ("case.label", "Case: {}"),
    ("path.open_title", "Open Run File"),
    ("path.save_title", "Save Operator"),
    ("path.file", "File"),
    (
        "path.open_hint",
        "A run or a trace (.oprobe), a prove (.prove.json) or an operator (op.toml).",
    ),
    (
        "path.save_hint",
        "A new file, or the op.toml of the same service, whose other settings stay.",
    ),
    ("path.empty", "Enter the file's path."),
    ("path.no_file", "There is no file {}."),
    (
        "plan.proof",
        "At most {} trials, the run's operator and the changed one in turn, {} in all at most.",
    ),
    (
        "plan.trial_traffic",
        "Each trial: about {} operations, {} requests, {} moved.",
    ),
    (
        "case.trace_line",
        "{} names an operator remedy: reproduce this trace's workload, then prove it on that run.",
    ),
    ("case.prove", "Prove"),
    ("case.save", "Save"),
    ("case.show_proof", "Show Proof"),
    ("operator.proving", "Proving"),
    ("operator.proof", "Proof"),
    ("notify.show", "Show Result"),
    ("notify.prove_result", "Prove of {} ended: {} · {} {}"),
    (
        "case.found_line",
        "{} names an operator remedy: prove what it brings.",
    ),
    (
        "case.proved_line",
        "Proved: save the change, then verify it.",
    ),
    (
        "case.proved_by_line",
        "Proved: {} {} [{}, {}]. Save the change, then verify it.",
    ),
    (
        "case.not_holding_line",
        "The change did not hold: no gain was proven.",
    ),
    (
        "case.saved_line",
        "Saved to {}: run it on this workload to verify.",
    ),
    (
        "case.verified_line",
        "Verified by run {}: {} against this run, within the proof.",
    ),
    (
        "case.short_line",
        "Run {} fell short of the proof ({} against this run).",
    ),
    (
        "case.observed_line",
        "Observed in production: {} {} against this run (no interval).",
    ),
    (
        "case.improved_line",
        "Production got better after the change: {} {} (observed, not proven).",
    ),
    (
        "case.unchanged_line",
        "Production did not change after the change: {} {}. Roll it back, or replay the new trace and prove again.",
    ),
    (
        "case.worse_line",
        "Production got worse after the change: {} {}. Roll it back, or replay the new trace and prove again.",
    ),
    (
        "case.unclear_line",
        "Run {} cannot tell yet ({} against this run): run it again.",
    ),
    (
        "operator.prove_progress",
        "Trial {} of at most {} · {} of at most {}",
    ),
    ("operator.pair", "Pair {}"),
    ("operator.pairs_count", "{} pairs of trials"),
    (
        "operator.secondary",
        "Secondary, not decisive (shares as percentage points, pp): {}",
    ),
    ("operator.proven_diff", "The proven diff"),
    (
        "operator.tested_diff",
        "The diff that was tested (not proven better)",
    ),
    ("operator.stopped", "Stopped."),
    ("prove.improved", "improved"),
    ("prove.trade_off", "trade-off"),
    ("prove.worse", "worse"),
    ("prove.inconclusive", "inconclusive"),
    // Compare
    ("compare.none", "Select two or more runs"),
    (
        "compare.none_hint",
        "Hold Ctrl and click runs in the sidebar, or run several operators at once.",
    ),
    ("compare.of", "{} runs compared"),
    ("compare.findings", "Findings"),
    ("compare.operator", "Operator diff"),
    ("compare.baseline", "(the first)"),
    ("compare.same", "same operator"),
    ("profile.distribution", "Latency distribution"),
    ("profile.verbs", "By verb"),
    ("plot.tail", "Share of operations slower than a latency"),
    (
        "plot.tail_buckets",
        "Share of operations slower than a latency (from the latency buckets)",
    ),
    ("plot.ops", "operations"),
    ("plot.throttled_secs", "throttled"),
    ("plot.error_secs", "errors"),
    ("plot.throttled_rate", "Throttled responses per second"),
    ("plot.errors_rate", "Failed operations per second"),
    ("plot.per_s", "per second"),
    ("plot.by_inflight", "Share throttled by requests in flight"),
    ("plot.throttled_share", "throttled"),
    ("plot.limit_interval", "limit interval"),
    ("plot.limit", "limit ≈ {}"),
    ("plot.convergence", "Change of the objective, pair by pair"),
    ("plot.pair_delta", "each pair"),
    ("plot.estimate", "estimate"),
    ("plot.interval", "95% interval"),
    ("plot.noise", "noise floor (A/A)"),
    ("plot.evidence", "Evidence"),
    ("verb.ops", "{} ops"),
    ("compare.cdf", "Latency distribution"),
    ("compare.goodput", "Goodput over time"),
    // Findings by code
    ("finding.throttling", "Throttling"),
    ("finding.rate_limit", "Request rate limit"),
    ("finding.key_limit", "Per-key limit"),
    ("finding.bandwidth_cap", "Bandwidth cap"),
    ("finding.tail_stragglers", "Server stragglers"),
    ("finding.hung_requests", "Hung requests"),
    ("finding.small_ranges", "Small range reads"),
    ("finding.slow_multipart", "Slow multipart writes"),
    ("finding.metadata_cost", "Metadata request cost"),
    ("finding.repeated_reads", "Re-reading the same bytes"),
    ("finding.serial_reads", "Reads one after another"),
    ("finding.cold_connections", "Cold connections"),
    ("finding.client_bound", "Client-bound"),
    ("finding.errors", "Errors"),
    ("finding.invalid_run", "Invalid run"),
    ("open.filter", "oprobe runs and traces"),
    ("open.button", "Open"),
    ("runs.operator_file", "Operator files"),
    ("delete.confirm", "Delete"),
    ("delete.moved_one", "Moved run {} to the trash."),
    ("delete.moved_many", "Moved {} runs to the trash."),
    ("quit.title_run", "A run is in progress. Stop it and quit?"),
    (
        "quit.title_prove",
        "A prove is in progress. Stop it and quit?",
    ),
    (
        "quit.detail",
        "oprobe stops it and removes its test data before it quits.",
    ),
    ("quit.confirm", "Stop and Quit"),
    ("quit.stopping_title", "Stopping before oprobe quits"),
    ("quit.run_stopping", "Stopping the run of {}…"),
    (
        "quit.run_cleaning",
        "Removing the test data of the run of {}…",
    ),
    ("quit.prove_stopping", "Stopping the prove of run {}…"),
    (
        "quit.prove_cleaning",
        "Removing the test data of the prove of run {}…",
    ),
    (
        "quit.waited",
        "{} s so far. oprobe quits when this is done, and waits {} s at most.",
    ),
    ("quit.gave_up_title", "The cleanup did not finish"),
    ("quit.run_left_stopping", "The run of {} had not stopped."),
    (
        "quit.run_left_cleaning",
        "The run of {} was still removing its test data.",
    ),
    (
        "quit.prove_left_stopping",
        "The prove of run {} had not stopped.",
    ),
    (
        "quit.prove_left_cleaning",
        "The prove of run {} was still removing its test data.",
    ),
    (
        "quit.left_detail",
        "Objects under its oprobe-run-…/ prefix may be left on the target. The next run against the same target removes them; oprobe quits by itself if the cleanup still finishes.",
    ),
    ("quit.anyway", "Quit Anyway"),
    ("notify.run_done", "The run finished"),
    ("notify.run_failed", "The run failed"),
    ("notify.run_stopped", "The run stopped"),
    ("notify.prove_done", "The prove finished"),
    ("menu.preferences", "Preferences"),
    ("menu.about", "About oprobe"),
    ("menu.exit", "Exit"),
    ("menu.quit_plain", "Quit"),
    ("menu.quit", "Quit oprobe"),
    ("menu.hide", "Hide oprobe"),
    ("menu.hide_others", "Hide Others"),
    ("menu.show_all", "Show All"),
    ("menu.close", "Close Window"),
    ("menu.undo", "Undo"),
    ("menu.redo", "Redo"),
    ("menu.cut", "Cut"),
    ("menu.copy", "Copy"),
    ("menu.paste", "Paste"),
    ("menu.select_all", "Select All"),
    ("menu.minimize", "Minimize"),
    ("menu.zoom", "Zoom"),
    ("side.runs", "Runs"),
    ("side.resize", "Resize the sidebar"),
    ("app.undo", "Undo"),
    ("app.copied", "Copied"),
    (
        "trust.corrupted",
        "{} of the {} objects read back came back corrupted.",
    ),
    ("trust.breaches", "The run's checks failed: {}."),
    (
        "range.whole_run",
        "Whole run (not recomputed for the range)",
    ),
    ("capacity.title", "Capacity"),
    ("capacity.rate", "rate ceiling {} requests/s"),
    ("capacity.inflight", "in-flight ceiling {} ({}–{})"),
    ("confidence.low", "low confidence"),
    ("confidence.medium", "medium confidence"),
    ("confidence.high", "high confidence"),
    ("hyp.in_flight_limit", "In-flight limit"),
    ("hyp.rate_limit", "Rate limit"),
    ("hyp.per_key_limit", "Per-key limit"),
    ("hyp.queueing", "Queueing"),
    ("hyp.bandwidth_cap", "Bandwidth cap"),
    ("hyp.client_bound", "Client-bound"),
    ("hyp.time_varying_limit", "Time-varying limit"),
    ("hyp.no_limit", "No limit"),
    ("profile.time_tail", "The slowest 1% of operations"),
    ("stage.send", "Send"),
    ("stage.ttfb", "Server (TTFB)"),
    ("stage.body", "Body"),
    ("stage.backoff", "Retry backoff"),
    ("plot.target", "target {}/s"),
    ("plot.rate_ceiling", "rate ceiling {}/s"),
    ("plot.cpu", "Client CPU (cores)"),
    ("plot.max", "max"),
    ("plot.missed", "missed arrivals"),
    ("insight.anatomy", "Where each latency band's time goes"),
    ("insight.mostly", "mostly {} ({})"),
    ("insight.few", "* fewer than {}: a hint, not a measure"),
    ("insight.load", "What more load and larger requests buy"),
    ("insight.served", "Requests served by requests in flight"),
    ("insight.ttfb", "Time to first byte by requests in flight"),
    (
        "insight.sizes",
        "Wait and transfer by request size (medians)",
    ),
    ("insight.read", "read"),
    ("insight.write", "write"),
    (
        "insight.size_row",
        "{} requests · waits {} · transfers {} · one stream {}",
    ),
    ("insight.efficiency", "Efficiency"),
    ("insight.headroom", "Headroom"),
    (
        "insight.first_attempt",
        "{} of operations succeeded at the first attempt",
    ),
    ("insight.wasted", "{} of requests and {} of bytes wasted"),
    ("insight.cpu", "{} CPU s/GiB"),
    (
        "insight.inflight_of",
        "{} requests in flight on average, {} of the fitted ceiling",
    ),
    ("insight.inflight", "{} requests in flight on average"),
    ("insight.slowest", "the slowest 1% take {} of the time"),
    ("insight.p99_stage", "mostly {} ({})"),
    ("insight.stages", "Operations in each stage"),
    ("insight.lanes", "Connections: dialed, busy, idle"),
    ("insight.lanes_of", "The first {} of {} connections"),
    ("units.title", "Units of work"),
    ("units.count", "{} units"),
    (
        "units.each",
        "Each: {} operations, {} requests, {} one after another, {} reads that waited for another read; {} of its time with the storage",
    ),
    ("units.order", "The order in one {} ({})"),
    ("units.more", "and {} more"),
    ("units.sent", "operation"),
    ("units.slow", "one slow operation, beyond a typical one"),
    ("units.storage", "storage"),
    ("units.own", "the application's own"),
    ("units.parts", "Where a unit's time goes (mean)"),
    ("units.pace", "Units in progress, by what they wait for"),
    ("units.retry", "waiting for a retry"),
    (
        "units.follow",
        "Each starts when another is done: a faster unit brings the next one sooner. A replay runs them so too.",
    ),
    (
        "units.scheduled",
        "They start at times of their own: a faster unit leaves more time between them.",
    ),
    (
        "units.held_up",
        "{} were held up by one slow operation ({}): {} of the mean {}; a typical operation takes {}",
    ),
    ("units.waited", "read sent after another read ended"),
    (
        "units.waited_note",
        "These may be able to run at once. The trace shows the order, not whether a read needed the one before it.",
    ),
    (
        "insight.sampled",
        "Read from a sample of the operations, each weighted by those it stands for.",
    ),
    ("effect.cut_none", "In this run: cut nothing"),
    (
        "effect.cut",
        "In this run: cut {} requests; {} operations then succeeded, {} failed",
    ),
    (
        "effect.limit",
        "In this run: {} of requests waited for a permit, {} on average; {} of the limit in use",
    ),
    ("effect.retry_none", "In this run: retried nothing"),
    (
        "effect.retry",
        "In this run: {} retries; {} operations rescued, {} given up; waited {} per retried operation",
    ),
    (
        "effect.cache",
        "In this run: {} of lookups hit; saved {} requests and {}",
    ),
    (
        "effect.not_observed",
        "In this run: its effect is not observed on its own",
    ),
    ("plot.served", "served"),
    ("plot.knee", "knee {}"),
    ("plot.conn_busy", "busy"),
    ("plot.conn_dial", "dialing"),
    ("chart.fact_stage", "most of the time in {} ({})"),
    (
        "chart.fact_knee",
        "nothing more is served past {} in flight",
    ),
    (
        "chart.fact_no_knee",
        "throughput still rises at the most in flight",
    ),
    (
        "chart.fact_knee_unknown",
        "this run cannot tell where throughput stops rising: vary the load to see",
    ),
    ("chart.fact_conns", "{} connections, busy {} of their time"),
    ("prove.steps", "Step by step"),
    ("prove.step_run", "This run's operator"),
    ("prove.kept", "kept"),
    ("prove.not_kept", "a trade-off, not kept"),
    ("prove.dropped", "dropped"),
    (
        "prove.total",
        "Total proof: this run's operator against the final one",
    ),
    (
        "prove.stages",
        "Time per operation by stage, before (A) and after (B)",
    ),
    ("operator.prove_step", "Step {}: {}"),
    ("operator.prove_total", "Total proof"),
    (
        "operator.objective_per_step",
        "Each change is judged on its own objective; the whole must improve one of goodput and p99 and not cost the other.",
    ),
    ("operator.prove_whole", "Whole operator instead"),
    (
        "plot.sizing_note",
        "{} · throttled {} · {} requests per operation",
    ),
    ("plot.sizing", "Sizing sweep"),
    ("plot.sizing_of", "Sizing sweep · {}"),
    ("plot.sizing_feasible", "objective"),
    ("plot.sizing_infeasible", "infeasible"),
    ("plot.sizing_value", "value {}"),
    ("profile.traffic", "Traffic"),
    ("traffic.remote", "{} remote · errors {} · p50 {} · p99 {}"),
    (
        "traffic.remotes",
        "{} remotes · errors {} · p50 {} · p99 {}",
    ),
    ("traffic.read", "read {} → {} moved ({}×)"),
    ("traffic.write", "written {} → {} moved ({}×)"),
    ("traffic.per_op", "{} requests per operation"),
    ("setup.schedule", "Schedule"),
    (
        "setup.schedule_of",
        "target {}/s · achieved {}/s · {} missed · lag p99 {} · max {}",
    ),
    ("operator.prove_notes", "How it was proved"),
    ("operator.prove_environment", "Environment"),
    (
        "operator.prove_run_hint",
        "Runs the baseline and the change in alternating trials until the difference is clear",
    ),
    (
        "operator.prove_stop_hint",
        "Stops the prove and removes its trial data",
    ),
    (
        "operator.save_toml_hint",
        "Writes the proven change into the operator file",
    ),
    ("runs.start_hint", "Starts the run against the lab"),
    (
        "runs.plan_hint",
        "Shows what the run will write before it starts",
    ),
    (
        "app.copy_failed",
        "Could not copy: the clipboard refused it.",
    ),
    ("runs.review_plan", "Review Plan"),
    ("runs.configured", "Configured"),
    ("runs.recent", "Recent"),
    ("runs.files", "Files"),
    ("runs.pick_file", "Choose op.toml…"),
    ("runs.choose", "Choose"),
    (
        "plan.first",
        "A real target is planned first: what the run writes, reads and deletes, and the budgets that stop it.",
    ),
    ("plan.planning", "Planning…"),
    ("plan.title", "The plan"),
    (
        "plan.traffic",
        "About {} operations, {} requests, {} moved.",
    ),
    ("plan.read_only", "Read-only: nothing is written."),
    (
        "plan.writes",
        "Writes {} objects under {}, then deletes {}.",
    ),
    (
        "plan.eta",
        "Takes about {}, with the dataset and the cleanup.",
    ),
    ("plan.budgets", "Stops at {}."),
    (
        "plan.no_budgets",
        "No budget is set: the run stops at the end of its window.",
    ),
    ("plan.target", "{} · {} · {} workers · {} warm-up + {}"),
    ("plan.max_requests", "{} requests"),
    ("settings.config", "Config file"),
    (
        "settings.config_hint",
        "Configured operators ([operators.NAME]) and defaults are read from the config file.",
    ),
    ("settings.storage", "Your storage"),
    (
        "settings.storage_hint",
        "Describe your bucket in an op.toml file and enter its path in New Run; credentials come from the environment (AWS_*, GOOGLE_APPLICATION_CREDENTIALS, AZURE_STORAGE_*), or from ${VARIABLES} the file names.",
    ),
    ("settings.storage_docs", "How to describe it"),
    ("settings.preferences", "Preferences"),
    ("dialog.close", "Close"),
    ("about.version", "Version {}"),
    (
        "about.tagline",
        "A profiler for OpenDAL operators: profile, explain, prove.",
    ),
    ("about.website", "Website"),
    ("about.license", "Apache License 2.0"),
    (
        "operator.proves_edits",
        "Proves your changes, with the values you set.",
    ),
    (
        "operator.proves_finding",
        "Proves the remedy of {}, sized from this run.",
    ),
    (
        "operator.proves_top",
        "Proves the whole operator: each finding's remedy in turn, what helps kept, then this run's operator against the final one.",
    ),
    // Brush, drill-down and honest charts (6.3 B5–B7, A4)
    ("plot.attempted", "attempted"),
    ("plot.throttled_responses", "throttled responses"),
    ("plot.too_few", "n={}, too few for {}"),
    ("plot.requests", "requests"),
    ("plot.retries", "retries"),
    ("chart.a11y_time", "{} over {}, {}–{}"),
    ("chart.a11y_empty", "{} over {}, no data"),
    ("chart.a11y_range", "{}, {} to {}"),
    ("heat.ops_per_cell", "{} ops per cell"),
    ("heat.a11y", "{} over {}, up to {} operations per cell"),
    ("timeline.requests", "Requests per second"),
    ("timeline.all_verbs", "{} · all verbs"),
    ("timeline.every_verb", "All verbs"),
    ("timeline.verb_filter", "Show the timeline of one verb"),
    ("range.title", "Selected {}–{}"),
    ("range.clear", "Clear"),
    (
        "range.hint",
        "Drag across a chart or the heatmap to select a time range; Escape or a double-click clears it.",
    ),
    (
        "range.counts",
        "{} operations · {} requests in the {} selected · failed per operation, throttled per request",
    ),
    (
        "range.missed",
        "{} arrivals never started: the percentiles are at least these",
    ),
    (
        "range.sampled",
        "Rows were sampled ({} kept): these counts are estimates, each row weighted by the operations it stands for.",
    ),
    ("range.empty", "No operation started in this range."),
    ("profile.examples", "Show {} examples"),
    ("profile.hide_examples", "Hide examples"),
    // What a term means, where it stands (the glossary's lines, docs/concepts.md)
    (
        "term.metric.goodput",
        "Successful operations per second: the work that got done. Failed ones do not count.",
    ),
    (
        "term.metric.bandwidth",
        "Bytes your operations read and wrote per second.",
    ),
    (
        "term.metric.p50",
        "Half of the operations took less than this.",
    ),
    (
        "term.metric.p99",
        "99 of 100 operations took less than this: the slowest 1 % took longer.",
    ),
    (
        "term.metric.p999",
        "999 of 1,000 operations took less than this.",
    ),
    (
        "term.metric.errors_of_ops",
        "The share of operations that returned an error after every retry.",
    ),
    (
        "term.metric.errors_of_attempts",
        "The share of attempts that failed. This trace does not link its retries, so it cannot tell which of them a retry recovered.",
    ),
    (
        "term.metric.throttled_of_requests",
        "The share of requests answered 429 or 503: the service refuses load. Retries often hide them from your code.",
    ),
    (
        "term.stage.queue",
        "Waiting inside the client for a permit or a free connection, before anything is sent.",
    ),
    ("term.stage.cache", "Time in the cache layer."),
    (
        "term.stage.connect",
        "Opening a connection: DNS, TCP and TLS. A reused connection has none.",
    ),
    ("term.stage.upload", "Sending the request and its body."),
    (
        "term.stage.server",
        "From the request sent to the first byte of the answer: the service's time and one network round trip.",
    ),
    ("term.stage.download", "Receiving the body."),
    (
        "term.stage.stall",
        "The body waited for your code to read it.",
    ),
    (
        "term.stage.retry",
        "Sleeping between attempts after a refused or failed one.",
    ),
    (
        "term.stage.client",
        "Time in your process outside any request.",
    ),
    ("menu.find", "Find…"),
    ("find.title", "Find"),
    ("find.placeholder", "Find a finding, a command or a run"),
    ("find.none", "Nothing matches."),
    ("find.findings", "Findings of this run"),
    ("find.commands", "Commands"),
    ("find.runs", "Runs"),
    ("evidence.title", "Operations and requests"),
    ("evidence.operations", "Operations"),
    ("evidence.requests", "Requests"),
    ("evidence.kind", "Kind"),
    ("evidence.every_kind", "Every kind"),
    ("evidence.all", "All"),
    ("evidence.only_failed", "Failed"),
    ("evidence.only_throttled", "Throttled"),
    ("evidence.only_retried", "Retried"),
    ("evidence.only_dialed", "New connection"),
    ("evidence.key", "Find in keys"),
    ("evidence.bytes", "Bytes"),
    ("evidence.attempt", "Attempt"),
    ("evidence.outcome", "Outcome"),
    ("evidence.ok", "ok"),
    ("evidence.failed", "failed"),
    ("evidence.no_answer", "no answer"),
    ("evidence.reading", "Reading the rows…"),
    ("evidence.count", "{} rows"),
    (
        "evidence.count_kept",
        "{} rows (the run kept a share of its operations)",
    ),
    ("evidence.none", "No row matches."),
    (
        "evidence.pick",
        "Choose a row to see its operation request by request.",
    ),
    (
        "evidence.no_operation",
        "The operation that sent this request was not kept.",
    ),
    ("evidence.of_finding", "Rows behind: {}"),
    ("evidence.show", "Show all in a table"),
    ("evidence.hide", "Hide the table"),
    ("drill.cell", "Operations at {} · {}–{}"),
    ("drill.api", "{} requests"),
    ("drill.close", "Close"),
    ("drill.api_hint", "Click an API to list its requests."),
    ("col.verb", "Verb"),
    ("col.latency", "Latency"),
    ("col.attempts", "Attempts"),
    ("col.at", "At"),
    ("col.total", "Total"),
    ("col.ttfb_only", "TTFB"),
    ("col.code", "Error code"),
    ("col.throttle_share", "Share of throttling"),
    ("sig.code", "error code"),
    ("sig.retry_after", "Retry-After"),
    ("sig.rtt", "rtt"),
    ("sig.min_rtt", "min rtt"),
    ("sig.retransmits", "retransmits"),
    ("sig.server_timing", "Server-Timing"),
    ("sig.tail_cut", "tail-cut"),
    ("sig.aborted", "body"),
    ("sig.cdn_pop", "edge PoP"),
    ("sig.age", "cache age"),
    ("sig.storage_class", "storage class"),
    ("sig.encryption", "encryption"),
    ("retry.tail_cuts", "Tail-cut hedged attempts"),
    ("write.skew", "part straggler {}×"),
    ("write.complete", "complete p99 {}"),
    ("list.path", "Lists"),
    (
        "list.summary",
        "{} pages across {} list ops ({} pages/op) · p50/p99 {} / {}",
    ),
    ("cache.title", "Client cache"),
    ("cache.summary", "{} hit ({} of {} lookups, mean {})"),
    ("operator.save_as_toml", "Save as op.toml…"),
    ("operator.compare_trials", "Compare A/B trials"),
    ("operator.stored_proves", "Stored proves · {}"),
    // 11.0 charts (C0–C7).
    ("plot.q_per", "{} per {}"),
    ("chart.fact_throttled", "throttled in {} of {} intervals"),
    ("chart.fact_failed", "failures in {} of {} intervals"),
    ("chart.fact_peak", "{} peaks at {} at {}"),
    ("chart.fact_marks", "p50 {}, p99 {}, p99.9 {}"),
    ("chart.fact_limit", "limit {} in flight, between {} and {}"),
    (
        "chart.fact_change",
        "{} after {} pairs, 95 % interval {} to {}",
    ),
    (
        "forest.heading",
        "Change by metric (95 % intervals; only the objective decides)",
    ),
    ("forest.objective", "{} (objective)"),
    ("forest.a11y", "Change by metric: {}"),
    ("forest.a11y_row_clear", "{} {}, excludes no change"),
    ("forest.a11y_row_open", "{} {}, includes no change"),
    ("plot.ttfb_typical", "typical time to first byte"),
    ("plot.queue_fit", "queue fit, {} served at once"),
    ("plot.servers", "{} served at once"),
    (
        "chart.fact_queue",
        "about {} of service with {} served at once: {} at {} in flight",
    ),
    (
        "plot.ttfb_by_inflight",
        "Time to first byte by requests in flight",
    ),
    ("plot.dial_p99", "dials p99 {}"),
    ("chart.fact_dials", "dials p99 up to {}"),
    ("plot.cold_connections", "Connections dialed per second"),
    ("plot.downloaded", "downloaded"),
    ("plot.uploaded", "uploaded"),
    ("plot.cap", "cap {}"),
    ("plot.bandwidth_dir", "Bandwidth of the capped direction"),
    ("plot.segment_rate", "segment rate"),
    ("chart.fact_segments", "{} change points: {}"),
    (
        "plot.stages_by_api",
        "Where each API's slowest 1 % spent its time",
    ),
    ("plot.api_tail", "p99 {} · slowest 1 % {}"),
    ("plot.api_tail_a11y", "{} slowest 1 % {}, most of it {}"),
    (
        "plot.stages_by_api_a11y",
        "Stages of each API's slowest requests: {}",
    ),
    ("dial.dns", "DNS"),
    ("dial.tcp", "TCP"),
    ("dial.proxy", "proxy"),
    ("dial.tls", "TLS"),
    ("plot.never_started", "at least: {} never started"),
    (
        "chart.fact_never_started",
        "{} of the arrivals never started: below that share the tail is a lower bound",
    ),
    ("compare.stage_change", "Change by stage, per operation"),
    (
        "compare.stage_change_a11y",
        "Change by stage against the first run, {}: {}",
    ),
    (
        "compare.stage_change_note",
        "Left: less time per operation than the first run; right: more. One run each side: run-to-run noise is in it.",
    ),
    ("promise.expected", "prove expected {} [{}, {}]"),
    ("promise.verified", "verifying run"),
    ("promise.production", "production"),
    ("promise.a11y", "Prove expected {} {} [{}, {}]; {}"),
    (
        "promise.a11y_within",
        "the {} observed {}, inside the interval",
    ),
    (
        "promise.a11y_outside",
        "the {} observed {}, outside the interval",
    ),
    ("app.toolbar", "Toolbar"),
    ("compare.title", "Runs compared"),
    ("compare.improved", "Production got better"),
    ("compare.by_unit", "per unit of work"),
    ("compare.unchanged", "Production did not change"),
    ("compare.worse", "Production got worse"),
    (
        "compare.not_comparable",
        "The two traces are not comparable",
    ),
    (
        "compare.production_note",
        "From the earlier trace to the later one, like compared with like. Observed, not proven: whatever else changed in between is in it.",
    ),
    ("menu.undo_delete", "Undo Delete"),
    ("menu.enter_full_screen", "Enter Full Screen"),
    ("menu.exit_full_screen", "Exit Full Screen"),
    ("preset.small-files", "Small files"),
    ("preset.large-objects", "Large objects"),
    ("preset.range-reads", "Range reads"),
    ("preset.list-stat", "Listing and stat"),
    ("preset.lake", "Lake (Parquet scans)"),
    ("preset.dataset", "Dataset (epochs)"),
];

static ZH: &[(&str, &str)] = &[
    ("plot.read_written", "读 + 写"),
    ("timeline.throughput", "吞吐"),
    ("timeline.problems", "每秒问题数"),
    ("conn.dialed_of", "预热期 {} · 测量窗口内 {}"),
    ("conn.dialed_window", "测量窗口内 {}"),
    ("conn.min_rtt", "最小往返时延（内核）"),
    (
        "conn.rtt_inflated",
        "平滑往返时延包含服务端处理时间和延迟确认；最小值才是网络本身的往返时延。",
    ),
    ("slice.cold", "首次读"),
    ("slice.warm", "重复读"),
    ("compare.p99", "p99 随时间"),
    ("compare.requests", "每秒请求"),
    ("compare.apis", "按 API 的请求"),
    ("compare.ttfb_p99", "首字节 p99"),
    ("compare.requests_of", "{} 个请求"),
    ("compare.requests_per_s", "请求/秒"),
    ("compare.failed", "失败操作/秒"),
    ("compare.retries", "重试/秒"),
    ("compare.throttled_count", "被限流的响应/秒"),
    ("ev.affected_apis_count", "受影响的 API"),
    ("ev.p50_ms", "操作 p50"),
    ("ev.p99_ms", "操作 p99"),
    ("ev.replayed_p99_ms", "采用该修复后的 p99（回放）"),
    ("ev.typical_ttfb_ms", "典型首字节时间"),
    ("ev.median_request_ms", "请求中位数"),
    ("ev.slowest_request_ms", "最慢的请求"),
    ("ev.straggler_ratio", "掉队请求"),
    ("ev.straggler_ttfb_ms", "掉队请求等待（p50）"),
    ("ev.time_cost_ratio", "占用的时间比例"),
    ("ev.throttled_request_ratio", "被限流的请求"),
    ("ev.throttled_op_ratio", "被限流的操作"),
    ("ev.error_ratio", "失败操作"),
    ("ev.p99_to_p50_ratio", "p99 / p50"),
    ("ev.overread_ratio", "多读"),
    ("ev.ttfb_ratio", "等待首字节的时间"),
    ("ev.retry_ratio", "重试退避的时间"),
    ("ev.queue_ratio", "排队时间"),
    ("ev.connect_ratio", "建连时间"),
    ("ev.body_time_ratio", "接收响应体的时间"),
    ("ev.upload_time_ratio", "上传时间"),
    ("ev.upload_ms_mean", "平均上传耗时"),
    ("ev.part_ms_mean", "平均分片请求耗时"),
    ("ev.busiest_inflight_count", "最繁忙时的在途请求数"),
    ("ev.busiest_queue_wait_ms", "此时在队列中的等待"),
    ("ev.busiest_ttfb_ms", "此时的首字节时间"),
    ("ev.ttfb_growth_ratio", "每多一个在途请求增加的等待"),
    ("ev.reuse_ratio", "连接复用"),
    ("ev.dns_p50_ms", "DNS p50"),
    ("ev.tcp_p50_ms", "TCP 建连 p50"),
    ("ev.tls_p50_ms", "TLS 握手 p50"),
    ("ev.cold_requests_count", "新连接上的请求"),
    ("ev.client_cpu_ratio", "客户端 CPU"),
    ("ev.sched_lag_p99_ms", "调度延迟 p99"),
    ("ev.hot_key_share_ratio", "最热的键的占比"),
    ("ev.explains_ratio", "可解释的比例"),
    ("ev.stream_bytes_per_s", "单流吞吐"),
    ("ev.fitted_bytes_per_s", "拟合带宽"),
    ("ev.typical_transfer_ms", "典型传输时间"),
    ("ev.fitted_requests_per_s", "拟合请求速率"),
    ("ev.fitted_inflight_count", "拟合上限（在途）"),
    ("ev.ceiling_lo_inflight_count", "不被限流的在途数上限"),
    ("ev.ceiling_hi_inflight_count", "开始限流的在途数"),
    (
        "ev.peak_inflight_per_op_count",
        "每个操作的在途请求（峰值）",
    ),
    ("ev.requests_per_op_mean", "每个操作的请求数"),
    ("ev.parts_per_op_mean", "每个操作的分片数"),
    ("ev.ops_per_unit_mean", "每次业务的操作数"),
    ("ev.round_trips_per_unit_mean", "每次业务中首尾相接的操作"),
    (
        "ev.waiting_reads_per_unit_mean",
        "每次业务中等待前一个的读取",
    ),
    ("ev.unit_held_up_ratio", "被单个慢操作拖住的业务"),
    ("ev.unit_p50_ms", "单次业务 p50"),
    ("ev.unit_storage_ratio", "单次业务中等存储的时间"),
    ("ev.units_count", "业务次数"),
    ("ev.inflight_per_op_mean", "每个操作的在途请求"),
    (
        "ev.extra_requests_per_1k_ops_mean",
        "每 1 000 个操作多出的请求",
    ),
    (
        "ev.saved_requests_per_1k_ops_mean",
        "每 1 000 次读省下的请求",
    ),
    ("ev.mean_request_bytes", "平均请求大小"),
    ("ev.tail_cut_deadline_ms", "Tail-cut 截止时间"),
    ("ev.accepted_requests_per_s", "限流期间被接受的请求"),
    ("ev.server_errors_count", "服务端错误"),
    ("ev.network_errors_count", "网络错误"),
    ("ev.failed_ops_count", "失败操作"),
    ("ev.failed_attempts_count", "失败的尝试"),
    ("ev.failed_attempt_ratio", "失败的尝试"),
    ("ev.hung_requests_count", "挂起的请求"),
    ("ev.timeouts_count", "超时"),
    ("ev.cut_requests_count", "被超时切断的请求"),
    ("ev.timeout_ms", "超时设置"),
    ("ev.list_limit_count", "请求的列目录页大小"),
    ("ev.mean_ttfb_ms", "平均首字节时间"),
    ("ev.pages_per_list_mean", "每次列目录的页数"),
    ("ev.put_ms_mean", "平均 PUT 耗时"),
    ("ev.sched_lag_limit_ms", "调度延迟上限"),
    ("ev.single_put_mib_mean", "平均单次 PUT 大小（MiB）"),
    ("ev.stat_reads_count", "先 stat 再读的次数"),
    ("ev.stat_time_ratio", "stat 占用的时间"),
    ("ev.throttled_responses_count", "被限流的响应"),
    ("ev.rate_limited_failures_count", "因速率限制失败"),
    ("ev.missed_arrivals_count", "错过的到达"),
    ("ev.window_s", "测量窗口"),
    ("app.dismiss", "关闭"),
    ("metric.p999", "p99.9"),
    ("metric.errors_of_ops", "失败操作"),
    ("metric.errors_of_attempts", "失败的尝试"),
    ("metric.throttled_of_requests", "被限流请求"),
    (
        "metric.counts",
        "{} 次操作 · {} 个请求 · 测量 {} · 失败按操作计，限流按请求计",
    ),
    ("trust.title", "这些数字需谨慎解读"),
    (
        "trust.saturated",
        "客户端已饱和（CPU {} · 调度延迟 p99 {}）：服务端耗时里可能混入了客户端自身的延迟。",
    ),
    (
        "trust.lagged",
        "客户端调度滞后（p99 {}），而 CPU 尚有余量（{}）：有东西占住了它的线程，延迟里包含这段等待。",
    ),
    ("trust.partial", "这是一次不完整的运行：{}。"),
    ("trust.missed", "开环负载中有 {} 的请求未能按时发起。"),
    ("trust.few", "只测到 {} 次操作：分位数只是粗略值。"),
    ("profile.requests", "按 API 的请求"),
    ("profile.retries", "重试与失败"),
    ("profile.details", "详情"),
    ("profile.setup", "运行配置"),
    ("col.api", "API"),
    ("col.requests", "请求"),
    ("col.status", "状态码"),
    ("col.ttfb", "首字节 p50 / p99"),
    ("col.total_p50_p99", "总耗时 p50 / p99"),
    ("col.bytes", "下行 / 上行"),
    ("col.reused", "复用"),
    ("col.key", "键"),
    ("col.share", "占比"),
    ("col.throttled", "被限流"),
    ("col.p99", "p99"),
    ("retry.retries", "重试次数"),
    ("retry.backoff", "两次尝试之间的等待"),
    ("retry.throttled", "限流响应"),
    ("retry.after", "服务端要求的最长 Retry-After"),
    ("retry.mean_wait", "每次重试的等待"),
    ("retry.past_retry_after", "比服务端要求的更久：代价在退避"),
    ("retry.errors", "其他错误"),
    ("retry.errors_split", "服务端 {} · 客户端 {} · 网络 {}"),
    ("retry.failed", "失败的操作"),
    ("retry.absent", "回答“不存在”"),
    ("retry.classes", "失败类别"),
    ("retry.unlinked", "未串联"),
    ("profile.trade_off", "代价"),
    (
        "tradeoff.cache",
        "CacheLayer 按对齐的分块缓存读到的数据：小范围读会先取回所在的整个分块一次；其他进程写入的变更要等缓存的元数据过期（一分钟）后才可见",
    ),
    (
        "tradeoff.tail_cut",
        "被截断的请求会重发：每个操作的请求更多，若被截断的请求已开始接收响应体，传输字节也更多",
    ),
    (
        "tradeoff.concurrent_chunks",
        "每次读取拆成多个范围请求：每个操作的请求更多",
    ),
    (
        "retry.unlinked_note",
        "每次尝试各算一个操作，不计为重试：把 handle.retry_notify() 传给 RetryLayer::with_notify",
    ),
    ("details.bytes", "请求的字节 → 实际传输"),
    ("bytes.read", "读取"),
    ("bytes.write", "写入"),
    ("bytes.wire", "线上（收 / 发）"),
    ("bytes.cache", "由缓存提供"),
    ("bytes.amplification", "放大"),
    (
        "bytes.amplification_of",
        "读 ×{} · 过读 ×{} · 写 ×{} · 每次操作 {} 个请求",
    ),
    ("details.hot_keys", "最热的键"),
    ("details.sizes", "对象大小"),
    ("details.prefixes", "前缀"),
    ("details.remotes", "服务端地址"),
    ("setup.target", "目标"),
    ("setup.endpoint", "Endpoint"),
    ("setup.workload", "负载"),
    ("setup.load", "压力"),
    ("setup.open_loop", "开环，每秒 {} 次操作"),
    ("setup.closed_loop", "闭环，{} 个 worker"),
    ("setup.duration", "时长"),
    ("setup.duration_of", "测量 {}（预热 {}）"),
    ("setup.dataset", "数据集"),
    ("setup.mix", "操作组成"),
    ("setup.seed", "随机种子"),
    ("setup.started", "开始时间"),
    ("setup.client", "客户端"),
    ("setup.kept", "保留的行数据"),
    ("setup.copy", "复制命令"),
    ("plot.inflight", "在途请求"),
    ("plot.peak", "每秒峰值"),
    (
        "compare.note",
        "每一列都只是一次运行，差异里包含运行之间的随机波动。要量化某个改动，请用“证明”。",
    ),
    ("menu.file", "文件"),
    ("menu.edit", "编辑"),
    ("menu.run", "运行"),
    ("menu.view", "显示"),
    ("menu.window", "窗口"),
    ("menu.help", "帮助"),
    ("menu.settings", "设置…"),
    ("menu.new_run", "新建运行…"),
    ("menu.open_file", "打开运行文件…"),
    ("menu.copy_id", "复制运行 ID"),
    ("menu.copy_command", "复制命令"),
    ("menu.reveal_mac", "在访达中显示"),
    ("menu.reveal_windows", "在资源管理器中显示"),
    ("menu.reveal", "在文件管理器中显示"),
    ("menu.run_again", "再次运行"),
    ("menu.stop", "停止"),
    ("menu.prove", "证明…"),
    ("menu.compare", "对比所选"),
    ("menu.compare_n", "对比 {} 次运行"),
    ("menu.compare_with", "与所选对比"),
    ("menu.delete", "删除…"),
    ("menu.open", "打开"),
    ("menu.hide_sidebar", "隐藏边栏"),
    ("menu.show_sidebar", "显示边栏"),
    ("menu.docs", "oprobe 文档"),
    ("menu.glossary", "术语表"),
    ("menu.primary", "主菜单"),
    ("side.running", "正在运行"),
    ("runs.blank", " "),
    ("runs.again", "按此命令重跑"),
    ("settings.title", "设置"),
    ("settings.language", "语言"),
    ("settings.data", "运行记录存放在"),
    ("dialog.cancel", "取消"),
    ("dialog.new_run", "新建运行"),
    ("dialog.done", "完成"),
    ("delete.title", "删除运行"),
    ("delete.one", "删除运行 {}？"),
    ("delete.many", "删除 {} 次运行？"),
    ("delete.detail", "它们和试验运行会移到废纸篓，可以撤销。"),
    ("app.failed", "操作未完成，请查看日志"),
    ("time.am", "上午{}"),
    ("time.pm", "下午{}"),
    ("app.lang_auto", "跟随系统"),
    ("app.loading", "加载中…"),
    ("app.running", "运行中"),
    ("nav.profile", "剖析"),
    ("nav.operator", "Operator"),
    ("runs.new", "新建运行"),
    ("runs.operator", "Operator"),
    (
        "runs.operator_hint",
        "s3://bucket/prefix、op.toml、配置中的名称，或 lab://demo",
    ),
    (
        "runs.reproduce_on",
        "请填同一服务的测试 bucket，不要填 trace 记录的那个：这次运行会写入它。",
    ),
    ("runs.start", "运行"),
    ("runs.stop", "停止"),
    ("runs.lab", "实验室"),
    ("runs.preset", "负载"),
    ("runs.duration", "时长"),
    ("runs.concurrency", "并发"),
    ("runs.existing", "已有前缀"),
    (
        "runs.existing_hint",
        "可选：只读压测已有数据前缀（不写入、不删除）",
    ),
    (
        "runs.several",
        "以空格分隔多个 Operator，它们会在同一负载上依次运行，并在“对比”中并排打开。",
    ),
    ("runs.live", "实时"),
    ("runs.history", "历史 · {} 次运行"),
    ("runs.empty", "还没有运行"),
    ("runs.profile_lab", "剖析实验室…"),
    (
        "runs.empty_hint",
        "先剖析本地实验室：带故障的 S3，无需凭证，几秒出结果。",
    ),
    ("runs.open", "打开运行 {}"),
    ("runs.delete", "删除 {}"),
    (
        "runs.need_operator",
        "请先输入 Operator：URL、op.toml 文件或 lab://demo",
    ),
    ("runs.bad_concurrency", "并发须为不小于 1 的整数"),
    ("lab.demo", "2.5% 的慢请求；在途请求超过 40 个时限流。"),
    ("lab.throttle", "在途请求超过 8 个时返回 503 SlowDown。"),
    ("lab.stragglers", "3% 的请求要等 400 ms 才响应。"),
    ("lab.bandwidth", "所有响应共享 16 MiB/s。"),
    ("lab.flaky", "4% 服务端错误，2% 连接重置。"),
    ("lab.ratelimit", "超过 100 次请求/秒时返回 503 SlowDown。"),
    ("phase.idle", "空闲"),
    ("phase.preparing dataset", "准备数据集"),
    ("phase.warming up", "预热中"),
    ("phase.measuring", "测量中"),
    ("phase.verifying", "校验中"),
    ("phase.cleaning up", "清理中"),
    ("phase.cleanup", "正在清理测试数据"),
    ("phase.done", "完成"),
    ("metric.goodput", "有效吞吐"),
    ("metric.bandwidth", "带宽"),
    ("metric.p50", "p50"),
    ("metric.p99", "p99"),
    ("metric.unit_mean", "单次业务耗时"),
    ("metric.errors", "错误"),
    ("metric.failed_ops", "失败的操作"),
    ("metric.requests_per_op", "每操作请求数"),
    ("metric.bytes_moved", "传输字节/读写字节"),
    ("metric.throttled", "被限流"),
    (
        "meaning.throttling",
        "服务以 429/503 拒绝请求，且拒绝随在途请求数增加：有并发上限。OpenDAL 默认重试每次拒绝后等满一秒；在客户端限制在途请求（layers.concurrent_limit.http，由 prove 定值）可避开这些拒绝。",
    ),
    (
        "meaning.rate_limit",
        "拒绝随请求速率增加（令牌桶），而不是随在途请求数：只减少并发并不能缓解，除非它降低了速率。",
    ),
    (
        "meaning.key_limit",
        "少数键或前缀承担了大部分请求并被限流，其余键正常服务。",
    ),
    (
        "meaning.bandwidth_cap",
        "总吞吐持平，而并行的流越多、每条流越慢：存在共享带宽上限（网卡、代理、端点或桶）。上传受限时补救是 layers.throttle.bandwidth；下载受限则不是层能解决的。",
    ),
    (
        "meaning.tail_stragglers",
        "少量请求等待服务器首字节的时间远长于同类请求；按 TailCutLayer 的规则重放显示，截断能缩短尾部。",
    ),
    (
        "meaning.hung_requests",
        "部分请求耗时数秒、达到中位数的二十倍以上，或因超时失败：设置 I/O 超时可让它们重试而不是一直等待。",
    ),
    (
        "meaning.small_ranges",
        "每次读取拆成多个小范围请求、各付一次往返（用 read.gap 合并），或大读取只走一条流（用 read.concurrent 拆分）。",
    ),
    (
        "meaning.slow_multipart",
        "分片上传逐片串行（write.concurrent 为 1），或大文件以单个 PUT 单流上传（未设 write.chunk）。",
    ),
    (
        "meaning.metadata_cost",
        "列举翻页过多（list.limit 小于服务自身的页大小，每页都是一次请求），或每次读取前先 stat（GET 前的 HEAD：去掉它是应用层的事，不是层）。",
    ),
    (
        "meaning.repeated_reads",
        "用内存缓存重放读取能省下大部分读请求（只在真实对象或声明的倾斜上判断）。",
    ),
    (
        "meaning.serial_reads",
        "每次业务里，有些读取要等前一个读取结束才发出。彼此不依赖结果的读取可以同时发出。",
    ),
    (
        "meaning.cold_connections",
        "请求在建立新连接（DNS、TCP、TLS）：keep-alive 关闭、HTTP/1.1 每个在途请求一条连接，或服务端主动关闭连接（那时补救在服务端，不是层）。",
    ),
    (
        "meaning.client_bound",
        "节奏可能由压测端决定：它的 CPU 繁忙、其调度滞后超过本次请求中位数的十分之一，或开环调度落后，是哪一种以证据为准；此时延迟和吞吐可能低估服务。只读计时的发现须远超滞后才保留，计数类发现始终保留；CPU 空闲时的调度滞后只作为其他发现下方的提醒。",
    ),
    (
        "meaning.errors",
        "操作因限流以外的原因失败，或请求以 5xx、断连失败并被重试吸收。失败的原因不同，改法也不同（缩短首次退避、增加重试、放宽超时，或修正权限与配置），以下面给出的为准。",
    ),
    (
        "meaning.invalid_run",
        "没有操作完成、失败超过 1%，或窗口短于预热：性能类发现被抑制，只保留限流与错误。",
    ),
    ("headline.clean", "没有发现问题：这次运行看起来正常。"),
    (
        "headline.unexplained",
        "没有发现能解释它的问题，但这次运行并不平稳：{}。",
    ),
    ("headline.also", "{}。这次运行并不平稳：{}。"),
    (
        "headline.unsteady",
        "第 {} 秒到第 {} 秒，操作的中位耗时为 {}，其余时间为 {}",
    ),
    (
        "headline.rising",
        "操作一路变慢，中位耗时为 {}（从第 {} 秒起），早先为 {}",
    ),
    (
        "headline.steady",
        "没有发现问题：这次运行看起来正常。负载没有变化，因此看不出上限：用更高的并发再运行一次来寻找。",
    ),
    ("runs.gone", "{} 已在应用之外被删除。"),
    ("verdict.ok", "正常"),
    ("verdict.review", "值得一看"),
    ("verdict.attention", "需关注"),
    ("verdict.critical", "严重"),
    ("severity.info", "提示"),
    ("severity.warning", "警告"),
    ("severity.critical", "严重"),
    ("stage.queue", "排队"),
    ("stage.cache", "缓存"),
    ("stage.connect", "建连"),
    ("stage.upload", "上传"),
    ("stage.server", "服务端 (TTFB)"),
    ("stage.download", "下载"),
    ("stage.retry", "重试退避"),
    ("stage.client", "客户端"),
    ("req.queue", "排队"),
    ("req.connect", "建连"),
    ("req.send", "发送"),
    ("req.ttfb", "首字节"),
    ("req.body", "响应体"),
    ("req.stall", "停顿"),
    ("req.retry", "重试退避"),
    ("req.client", "客户端"),
    ("profile.none", "没有打开的运行"),
    ("profile.none_hint", "在边栏中选择一次运行，或新建一次。"),
    ("profile.measuring", "正在测量"),
    ("profile.measuring_hint", "运行结束后会在这里打开。"),
    ("profile.to_operator", "在 Operator 中打开"),
    ("profile.time", "时间花在哪里"),
    ("profile.findings", "发现 · {}"),
    (
        "profile.no_findings",
        "无需修复：这次运行没有建议的层改动。",
    ),
    ("profile.remedy", "改法"),
    ("profile.advice", "建议"),
    ("profile.try_remedy", "证明这个改法"),
    ("profile.try_remedy_of", "证明 {} 的改法"),
    ("profile.slowest", "最慢的操作 · 请求瀑布图"),
    (
        "profile.rows_pending",
        "正在读取请求明细… 时间范围和瀑布图随后可用",
    ),
    ("profile.hover", "指向一个请求以查看各阶段"),
    ("profile.timeline", "时间线"),
    ("profile.latency", "延迟"),
    ("profile.heatmap", "请求延迟随时间分布"),
    ("profile.connections", "连接"),
    ("profile.warnings", "警告"),
    ("conn.dialed", "新建连接数"),
    ("conn.reuse", "复用连接的请求"),
    ("conn.not_observed", "未观测（Operator 自带的 HTTP 客户端）"),
    ("conn.protocols", "协议"),
    ("conn.peak", "在途请求峰值"),
    ("conn.dial_failures", "建连失败"),
    ("conn.proxy", "代理"),
    ("conn.proxy_connect", "代理 CONNECT"),
    ("conn.rtt", "平滑往返时延（内核）"),
    ("conn.retransmitting", "发生重传的连接"),
    ("conn.retransmitting_of", "{} / {} · {} 个分段"),
    ("conn.limited", "发送受限于"),
    ("conn.limited_of", "接收窗口 {} · 发送缓冲区 {} 的时间"),
    ("conn.delivery", "投递速率 p50"),
    ("conn.tls_handshakes", "TLS 握手"),
    (
        "conn.tls_handshakes_of",
        "{} 次 · {} 复用会话 · {} 次 HelloRetryRequest",
    ),
    ("conn.cold_start", "冷启动"),
    ("conn.cold_start_of", "预热期建连：建连 {} · 首批操作 {}"),
    ("write.path", "写入"),
    ("write.part_size", "分片大小 {}"),
    ("write.asked", "请求的是 {}"),
    ("write.service", "服务支持 {}–{}"),
    ("write.parts", "{} 个分片，平均 {}"),
    ("details.cold_warm", "键的首次读 / 重复读"),
    ("details.labels", "标签（应用当时在做什么）"),
    ("col.errors", "错误"),
    ("verb.rates", "{}/s · {} MiB/s · {} 请求/操作"),
    ("verb.throttled", "被限流 {}"),
    (
        "plot.hot_keys_throttling",
        "最热的键 · 占全部请求，与占全部限流",
    ),
    ("plot.hot_keys_requests", "最热的键 · 占全部请求"),
    ("plot.new_connections", "新建连接"),
    ("plot.cpu_cores", "客户端 CPU（核）"),
    ("plot.failed_ops", "失败的操作"),
    ("profile.await_tree", "在途时的异步调用栈"),
    ("sig.streams", "h2 打开的流"),
    ("sig.upload_acked", "上传被确认于"),
    ("sig.send_buffered", "交给内核于"),
    ("sig.cache_status", "CDN 缓存"),
    ("sig.region", "区域"),
    ("sig.request_id", "请求 ID"),
    ("sig.error", "错误"),
    ("sig_val.hedged", "对冲取消"),
    ("sig_val.incomplete", "未读完"),
    ("operator.none", "还没有 Operator"),
    (
        "operator.none_hint",
        "请先打开一次运行：要修改和验证的就是它的 Operator。",
    ),
    ("operator.of_run", "运行 {} 的 Operator"),
    ("operator.remedies", "各项发现的改法"),
    ("operator.no_remedies", "这次运行的发现都不涉及层的改动。"),
    ("operator.apply", "证明"),
    ("operator.section.layers", "层"),
    ("operator.section.read", "读取"),
    ("operator.section.write", "写入"),
    ("operator.section.list", "列举"),
    ("operator.section.http", "HTTP 客户端"),
    ("operator.default", "默认"),
    ("operator.changed", "已修改"),
    ("operator.remedy_of", "改法：{}"),
    ("operator.changes", "改动"),
    (
        "operator.no_changes",
        "还没有改动：在上方切换一个层或修改一个值。",
    ),
    ("operator.diff", "改动的 Rust 与 op.toml 形式"),
    ("operator.copy_rust", "复制 Rust"),
    ("operator.copy_toml", "复制 TOML"),
    ("operator.copy_options", "复制 OpenDAL 选项"),
    (
        "operator.copy_options_hint",
        "改动后的各层，写成 Operator::from_uri 接受的选项（OpenDAL 0.60）",
    ),
    ("operator.save_toml", "写入 op.toml"),
    ("operator.saved_toml", "已写入 {}。"),
    ("operator.run_saved", "用保存的 Operator 运行"),
    ("operator.reset", "重置"),
    ("operator.prove", "证明"),
    (
        "operator.prove_hint",
        "交替进行的 A/B 试验会判断改动是否改善你的目标。发现的改法会按这次运行确定取值，与 `oprobe prove RUN CODE` 相同；你手动修改的值按你设定的值证明。",
    ),
    ("operator.objective", "目标"),
    ("operator.budget", "预算"),
    ("operator.prove_run", "证明"),
    ("operator.reproduce", "复现此负载"),
    ("wf.warm", "复用"),
    (
        "plot.prove_tail",
        "延迟尾部 · A（当前）与 B（改动后），全部试验",
    ),
    ("plot.served_of_peak", "已服务，占最高值（{}）"),
    ("wf.cold", "新建"),
    (
        "operator.reproduce_hint",
        "生产 trace 本身没有可用来证明改动的负载。「复现此负载」会在你指定的测试 bucket 上运行一个与它相似的负载（操作比例、range 大小、热点 key 和并发），先给出计划；再在那次运行上证明改动。",
    ),
    ("operator.prove_planning", "正在规划证明…"),
    ("case.found", "已发现"),
    ("case.proving", "证明中"),
    ("case.proved", "已证明"),
    ("case.not_holding", "未成立"),
    ("case.saved", "已保存"),
    ("case.verified", "已验证"),
    ("case.observed", "上线后变好"),
    ("case.label", "案例：{}"),
    ("path.open_title", "打开运行文件"),
    ("path.save_title", "保存 Operator"),
    ("path.file", "文件"),
    (
        "path.open_hint",
        "运行或 trace（.oprobe）、证明（.prove.json）或 Operator 文件（op.toml）。",
    ),
    (
        "path.save_hint",
        "新文件，或同一服务的 op.toml：其中其他设置保持不变。",
    ),
    ("path.empty", "请输入文件路径。"),
    ("path.no_file", "没有文件 {}。"),
    (
        "plan.proof",
        "最多 {} 次试验，原 Operator 与改动后的交替进行，总共最长 {}。",
    ),
    (
        "plan.trial_traffic",
        "每次试验：约 {} 次操作，{} 次请求，传输 {}。",
    ),
    (
        "case.trace_line",
        "发现项「{}」给出了一个 Operator 改法：先复现这份 trace 的负载，再在那次运行上证明它。",
    ),
    ("case.prove", "证明"),
    ("case.save", "保存"),
    ("case.show_proof", "查看证明"),
    ("operator.proving", "正在证明"),
    ("operator.proof", "证明结果"),
    ("notify.show", "查看结果"),
    ("notify.prove_result", "运行 {} 的证明结束：{} · {} {}"),
    (
        "case.found_line",
        "发现项「{}」给出了一个 Operator 改法：证明它的收益。",
    ),
    ("case.proved_line", "已证明：保存这项改动，然后验证它。"),
    (
        "case.proved_by_line",
        "已证明：{} {}，区间 [{}, {}]。保存这项改动，然后验证它。",
    ),
    ("case.not_holding_line", "改动未成立：没有证明出收益。"),
    ("case.saved_line", "已保存到 {}：在这个负载上运行它来验证。"),
    (
        "case.verified_line",
        "已由运行 {} 验证：相对本次运行 {}，在证明区间内。",
    ),
    ("case.short_line", "运行 {} 未达到证明（相对本次运行 {}）。"),
    (
        "case.observed_line",
        "已在生产中观测：{} 相对本次运行 {}（无区间）。",
    ),
    (
        "case.improved_line",
        "上线后生产变好了：{} {}（观测所得，不是证明）。",
    ),
    (
        "case.unchanged_line",
        "上线后生产没有变化：{} {}。请回滚，或回放新录制再证明一次。",
    ),
    (
        "case.worse_line",
        "上线后生产变差了：{} {}。请回滚，或回放新录制再证明一次。",
    ),
    (
        "case.unclear_line",
        "运行 {} 还无法下结论（相对本次运行 {}）：请再运行一次。",
    ),
    (
        "operator.prove_progress",
        "第 {} 次试验，最多 {} 次 · 已用 {}，最长 {}",
    ),
    ("operator.pair", "第 {} 对"),
    ("operator.pairs_count", "{} 对试验"),
    (
        "operator.secondary",
        "次要指标，不决定结论（占比为百分点差，pp）：{}",
    ),
    ("operator.proven_diff", "已证明的改动"),
    ("operator.tested_diff", "测试过的改动（没有证明出收益）"),
    ("operator.stopped", "已停止。"),
    ("prove.improved", "有改善"),
    ("prove.trade_off", "有取舍"),
    ("prove.worse", "变差"),
    ("prove.inconclusive", "无定论"),
    ("compare.none", "请选择两次或更多运行"),
    (
        "compare.none_hint",
        "在边栏中按住 Ctrl 点选运行，或一次运行多个 Operator。",
    ),
    ("compare.of", "对比 {} 次运行"),
    ("compare.findings", "发现"),
    ("compare.operator", "Operator 差异"),
    ("compare.baseline", "（第一个）"),
    ("compare.same", "Operator 相同"),
    ("profile.distribution", "延迟分布"),
    ("profile.verbs", "按操作类型"),
    ("plot.tail", "慢于该延迟的操作占比"),
    ("plot.tail_buckets", "慢于该延迟的操作占比（来自延迟分桶）"),
    ("plot.ops", "操作"),
    ("plot.throttled_secs", "被限流"),
    ("plot.error_secs", "出错"),
    ("plot.throttled_rate", "每秒被限流的响应"),
    ("plot.errors_rate", "每秒失败的操作"),
    ("plot.per_s", "每秒"),
    ("plot.by_inflight", "按在途请求数的被限流比例"),
    ("plot.throttled_share", "被限流"),
    ("plot.limit_interval", "上限区间"),
    ("plot.limit", "上限 ≈ {}"),
    ("plot.convergence", "目标指标的变化（逐对）"),
    ("plot.pair_delta", "每一对"),
    ("plot.estimate", "估计"),
    ("plot.interval", "95% 区间"),
    ("plot.noise", "噪声底线（A/A）"),
    ("plot.evidence", "证据"),
    ("verb.ops", "{} 次"),
    ("compare.cdf", "延迟分布"),
    ("compare.goodput", "有效吞吐随时间"),
    ("finding.throttling", "限流"),
    ("finding.rate_limit", "请求速率限制"),
    ("finding.key_limit", "单键限制"),
    ("finding.bandwidth_cap", "带宽上限"),
    ("finding.tail_stragglers", "服务端慢请求"),
    ("finding.hung_requests", "挂起的请求"),
    ("finding.small_ranges", "过小的范围读"),
    ("finding.slow_multipart", "分片写入缓慢"),
    ("finding.metadata_cost", "元数据请求开销"),
    ("finding.repeated_reads", "重复读取相同数据"),
    ("finding.serial_reads", "读取一个接一个"),
    ("finding.cold_connections", "冷连接"),
    ("finding.client_bound", "受限于客户端"),
    ("finding.errors", "错误"),
    ("finding.invalid_run", "无效运行"),
    ("open.filter", "oprobe 运行与追踪"),
    ("open.button", "打开"),
    ("runs.operator_file", "Operator 文件"),
    ("delete.confirm", "删除"),
    ("delete.moved_one", "已将运行 {} 移到废纸篓。"),
    ("delete.moved_many", "已将 {} 次运行移到废纸篓。"),
    ("quit.title_run", "有运行正在进行。要停止它并退出吗？"),
    ("quit.title_prove", "有证明正在进行。要停止它并退出吗？"),
    ("quit.detail", "oprobe 会先停止它并清理测试数据，然后退出。"),
    ("quit.confirm", "停止并退出"),
    ("quit.stopping_title", "退出前正在停止"),
    ("quit.run_stopping", "正在停止对 {} 的运行…"),
    ("quit.run_cleaning", "正在清理对 {} 的运行的测试数据…"),
    ("quit.prove_stopping", "正在停止对运行 {} 的证明…"),
    ("quit.prove_cleaning", "正在清理对运行 {} 的证明的测试数据…"),
    (
        "quit.waited",
        "已等待 {} 秒。完成后 oprobe 即退出，最多等待 {} 秒。",
    ),
    ("quit.gave_up_title", "清理未能完成"),
    ("quit.run_left_stopping", "对 {} 的运行尚未停止。"),
    ("quit.run_left_cleaning", "对 {} 的运行仍在清理测试数据。"),
    ("quit.prove_left_stopping", "对运行 {} 的证明尚未停止。"),
    (
        "quit.prove_left_cleaning",
        "对运行 {} 的证明仍在清理测试数据。",
    ),
    (
        "quit.left_detail",
        "目标上其 oprobe-run-…/ 前缀下可能留有对象。下次对同一目标的运行会将其删除；如果清理仍然完成，oprobe 会自行退出。",
    ),
    ("quit.anyway", "仍然退出"),
    ("notify.run_done", "运行已完成"),
    ("notify.run_failed", "运行失败"),
    ("notify.run_stopped", "运行已停止"),
    ("notify.prove_done", "证明已完成"),
    ("menu.preferences", "偏好设置"),
    ("menu.about", "关于 oprobe"),
    ("menu.exit", "退出"),
    ("menu.quit_plain", "退出"),
    ("menu.quit", "退出 oprobe"),
    ("menu.hide", "隐藏 oprobe"),
    ("menu.hide_others", "隐藏其他"),
    ("menu.show_all", "全部显示"),
    ("menu.close", "关闭窗口"),
    ("menu.undo", "撤销"),
    ("menu.redo", "重做"),
    ("menu.cut", "剪切"),
    ("menu.copy", "复制"),
    ("menu.paste", "粘贴"),
    ("menu.select_all", "全选"),
    ("menu.minimize", "最小化"),
    ("menu.zoom", "缩放"),
    ("side.runs", "运行"),
    ("side.resize", "调整边栏宽度"),
    ("app.undo", "撤销"),
    ("app.copied", "已复制"),
    (
        "trust.corrupted",
        "有 {} 个对象读回时已损坏（共读回 {} 个）。",
    ),
    ("trust.breaches", "运行检查未通过：{}。"),
    ("range.whole_run", "整次运行（未按所选区间重算）"),
    ("capacity.title", "容量"),
    ("capacity.rate", "速率上限 {} 请求/秒"),
    ("capacity.inflight", "在途上限 {}（{}–{}）"),
    ("confidence.low", "低置信度"),
    ("confidence.medium", "中等置信度"),
    ("confidence.high", "高置信度"),
    ("hyp.in_flight_limit", "在途请求上限"),
    ("hyp.rate_limit", "速率上限"),
    ("hyp.per_key_limit", "单键上限"),
    ("hyp.queueing", "排队"),
    ("hyp.bandwidth_cap", "带宽上限"),
    ("hyp.client_bound", "受限于客户端"),
    ("hyp.time_varying_limit", "随时间变化的上限"),
    ("hyp.no_limit", "未触及上限"),
    ("profile.time_tail", "最慢的 1% 操作"),
    ("stage.send", "发送"),
    ("stage.ttfb", "服务端 (TTFB)"),
    ("stage.body", "响应体"),
    ("stage.backoff", "重试退避"),
    ("plot.target", "目标 {}/s"),
    ("plot.rate_ceiling", "速率上限 {}/s"),
    ("plot.cpu", "客户端 CPU（核）"),
    ("plot.max", "最大值"),
    ("plot.missed", "错过的到达"),
    ("insight.anatomy", "各延迟段的时间去向"),
    ("insight.mostly", "主要在{}（{}）"),
    ("insight.few", "* 少于 {} 个：仅供参考"),
    ("insight.load", "更高并发与更大请求的收益"),
    ("insight.served", "各在途数下完成的请求"),
    ("insight.ttfb", "各在途数下的首字节时间"),
    ("insight.sizes", "各请求大小的等待与传输（中位数）"),
    ("insight.read", "读"),
    ("insight.write", "写"),
    (
        "insight.size_row",
        "{} 个请求 · 等待 {} · 传输 {} · 单流 {}",
    ),
    ("insight.efficiency", "效率"),
    ("insight.headroom", "余量"),
    ("insight.first_attempt", "{} 的操作一次成功"),
    ("insight.wasted", "浪费了 {} 的请求、{} 的字节"),
    ("insight.cpu", "每 GiB 用 {} CPU 秒"),
    ("insight.inflight_of", "平均在途 {} 个请求，占拟合上限的 {}"),
    ("insight.inflight", "平均在途 {} 个请求"),
    ("insight.slowest", "最慢的 1% 占用 {} 的时间"),
    ("insight.p99_stage", "其中主要是{}（{}）"),
    ("insight.stages", "各阶段中的操作数"),
    ("insight.lanes", "连接：建连、忙、空闲"),
    ("insight.lanes_of", "前 {} 条连接，共 {} 条"),
    ("units.title", "一次业务"),
    ("units.count", "{} 次"),
    (
        "units.each",
        "平均每次：{} 个操作，{} 个请求，{} 个首尾相接，{} 个读取等前一个读取结束才发出；{} 的时间在等存储",
    ),
    ("units.order", "一次 {} 内的先后顺序（{}）"),
    ("units.more", "另有 {} 个"),
    ("units.sent", "操作"),
    ("units.slow", "单个慢操作，超出常见耗时的部分"),
    ("units.storage", "存储"),
    ("units.own", "应用自身"),
    ("units.parts", "一次业务的时间花在哪里（平均）"),
    ("units.pace", "同时进行的业务，以及它们在等什么"),
    ("units.retry", "等待重试"),
    (
        "units.follow",
        "做完一次才开始下一次：一次变快，下一次就来得更早。回放也按这个节奏进行。",
    ),
    (
        "units.scheduled",
        "每次业务按自己的时间开始：一次变快，只是中间空闲更多。",
    ),
    (
        "units.held_up",
        "{} 被单个慢操作（{}）拖住：平均多花 {}（一次平均 {}，常见操作只需 {}）",
    ),
    ("units.waited", "等前一个读取结束才发出的读取"),
    (
        "units.waited_note",
        "这些读取可能可以并发。录制只看得到先后，看不出后一个是否需要前一个的结果。",
    ),
    (
        "insight.sampled",
        "由抽样的操作计算，每个按其代表的数量加权。",
    ),
    ("effect.cut_none", "本次运行：没有切断请求"),
    (
        "effect.cut",
        "本次运行：切断 {} 个请求；随后 {} 个操作成功，{} 个失败",
    ),
    (
        "effect.limit",
        "本次运行：{} 的请求等待过许可，平均 {}；上限用了 {}",
    ),
    ("effect.retry_none", "本次运行：没有重试"),
    (
        "effect.retry",
        "本次运行：重试 {} 次；救回 {} 个操作，放弃 {} 个；每个重试过的操作等待 {}",
    ),
    (
        "effect.cache",
        "本次运行：{} 的查找命中；省下 {} 个请求、{}",
    ),
    ("effect.not_observed", "本次运行：无法单独观测它的作用"),
    ("plot.served", "完成"),
    ("plot.knee", "拐点 {}"),
    ("plot.conn_busy", "忙"),
    ("plot.conn_dial", "建连"),
    ("chart.fact_stage", "多数时间在{}（{}）"),
    ("chart.fact_knee", "在途超过 {} 个后不再多完成"),
    ("chart.fact_no_knee", "在途最多时吞吐仍在上升"),
    (
        "chart.fact_knee_unknown",
        "这次运行看不出吞吐在哪里停止上升：改变负载再看",
    ),
    ("chart.fact_conns", "{} 条连接，{} 的时间在忙"),
    ("prove.steps", "逐步改进"),
    ("prove.step_run", "本次运行的 Operator"),
    ("prove.kept", "保留"),
    ("prove.not_kept", "有得有失，未保留"),
    ("prove.dropped", "放弃"),
    (
        "prove.total",
        "总证明：本次运行的 Operator 对最终的 Operator",
    ),
    (
        "prove.stages",
        "每个操作在各阶段的时间，改前（A）与改后（B）",
    ),
    ("operator.prove_step", "第 {} 步：{}"),
    ("operator.prove_total", "总证明"),
    (
        "operator.objective_per_step",
        "每项改动按各自的目标判断；整体必须改善 goodput 或 p99 之一，且另一项不变差。",
    ),
    ("operator.prove_whole", "改为证明整个 Operator"),
    ("plot.sizing_note", "{} · 限流 {} · 每个操作 {} 个请求"),
    ("plot.sizing", "取值扫描"),
    ("plot.sizing_of", "取值扫描 · {}"),
    ("plot.sizing_feasible", "目标值"),
    ("plot.sizing_infeasible", "不可行"),
    ("plot.sizing_value", "取值 {}"),
    ("profile.traffic", "流量"),
    ("traffic.remotes", "{} 个远端 · 错误 {} · p50 {} · p99 {}"),
    ("traffic.remote", "{} 个远端 · 错误 {} · p50 {} · p99 {}"),
    ("traffic.read", "读取 {} → 实际传输 {}（{}×）"),
    ("traffic.write", "写入 {} → 实际传输 {}（{}×）"),
    ("traffic.per_op", "每次操作 {} 个请求"),
    ("setup.schedule", "调度"),
    (
        "setup.schedule_of",
        "目标 {}/s · 实际 {}/s · 错过 {} · 延迟 p99 {} · 最大 {}",
    ),
    ("operator.prove_notes", "证明方法"),
    ("operator.prove_environment", "环境"),
    (
        "operator.prove_run_hint",
        "交替运行基线与改动的试验，直到差异明确",
    ),
    ("operator.prove_stop_hint", "停止证明并删除其试验数据"),
    (
        "operator.save_toml_hint",
        "把已证明的改动写入 Operator 文件",
    ),
    ("runs.start_hint", "对实验室开始运行"),
    ("runs.plan_hint", "开始前先显示这次运行将写入什么"),
    ("app.copy_failed", "未能复制：剪贴板拒绝了写入。"),
    ("runs.review_plan", "查看计划"),
    ("runs.configured", "已配置"),
    ("runs.recent", "最近使用"),
    ("runs.files", "文件"),
    ("runs.pick_file", "选择 op.toml…"),
    ("runs.choose", "选择"),
    (
        "plan.first",
        "真实目标会先生成计划：运行会写入、读取和删除什么，以及会让它停止的预算。",
    ),
    ("plan.planning", "正在生成计划…"),
    ("plan.title", "计划"),
    ("plan.traffic", "约 {} 次操作、{} 个请求、传输 {}。"),
    ("plan.read_only", "只读：不写入任何数据。"),
    ("plan.writes", "写入 {} 个对象（位于 {}），之后删除 {} 个。"),
    ("plan.eta", "约需 {}（含数据准备与清理）。"),
    ("plan.budgets", "达到 {} 时停止。"),
    ("plan.no_budgets", "未设置预算：运行在测量窗口结束时停止。"),
    ("plan.target", "{} · {} · {} 并发 · 预热 {} + {}"),
    ("plan.max_requests", "{} 个请求"),
    ("settings.config", "配置文件"),
    (
        "settings.config_hint",
        "已配置的 Operator（[operators.NAME]）和默认值从配置文件读取。",
    ),
    ("settings.storage", "你的存储"),
    (
        "settings.storage_hint",
        "在 op.toml 文件中描述你的存储桶，并在“新建运行”中输入它的路径；凭证来自环境变量（AWS_*、GOOGLE_APPLICATION_CREDENTIALS、AZURE_STORAGE_*），或文件中引用的 ${变量}。",
    ),
    ("settings.storage_docs", "如何描述"),
    ("settings.preferences", "偏好设置"),
    ("dialog.close", "关闭"),
    ("about.version", "版本 {}"),
    (
        "about.tagline",
        "OpenDAL Operator 的性能剖析器：剖析、解释、证明。",
    ),
    ("about.website", "网站"),
    ("about.license", "Apache License 2.0"),
    ("operator.proves_edits", "证明你的改动，使用你设定的值。"),
    (
        "operator.proves_finding",
        "证明 {} 的改法，取值按这次运行确定。",
    ),
    (
        "operator.proves_top",
        "证明整个 Operator：逐项尝试每个发现的改法，保留有效的，最后用本次运行的 Operator 对比最终的 Operator。",
    ),
    // 刷选、下钻与如实的图表（6.3 B5–B7、A4）
    ("plot.attempted", "尝试"),
    ("plot.throttled_responses", "被限流的响应"),
    ("plot.too_few", "n={}，样本太少，无法估计 {}"),
    ("plot.requests", "请求"),
    ("plot.retries", "重试"),
    ("chart.a11y_time", "{}，共 {}，{}–{}"),
    ("chart.a11y_empty", "{}，共 {}，无数据"),
    ("chart.a11y_range", "{}，{} 至 {}"),
    ("heat.ops_per_cell", "每格 {} 次操作"),
    ("heat.a11y", "{}，共 {}，每格最多 {} 次操作"),
    ("timeline.requests", "每秒请求"),
    ("timeline.all_verbs", "{} · 全部操作类型"),
    ("timeline.every_verb", "全部操作类型"),
    ("timeline.verb_filter", "只看一种操作类型的时间线"),
    ("range.title", "已选 {}–{}"),
    ("range.clear", "清除"),
    (
        "range.hint",
        "在图表或热力图上拖动可选择时间范围；按 Esc 或双击清除。",
    ),
    (
        "range.counts",
        "{} 次操作 · {} 个请求 · 所选 {} · 失败按操作计，限流按请求计",
    ),
    ("range.missed", "{} 次到达从未开始：百分位数至少为所示值"),
    (
        "range.sampled",
        "记录行经过抽样（保留 {}）：这些计数是估计值，每行按其代表的操作数加权。",
    ),
    ("range.empty", "这段时间内没有开始的操作。"),
    ("profile.examples", "显示 {} 个示例"),
    ("profile.hide_examples", "隐藏示例"),
    // What a term means, where it stands (the glossary's lines, docs/concepts.md)
    (
        "term.metric.goodput",
        "每秒成功的操作数，也就是真正完成的工作，不含失败的操作。",
    ),
    ("term.metric.bandwidth", "操作每秒读写的字节数。"),
    ("term.metric.p50", "一半的操作比这更快。"),
    (
        "term.metric.p99",
        "每 100 个操作有 99 个比这更快；最慢的 1% 比这更慢。",
    ),
    ("term.metric.p999", "每 1000 个操作有 999 个比这更快。"),
    (
        "term.metric.errors_of_ops",
        "重试之后仍然返回错误的操作所占的比例。",
    ),
    (
        "term.metric.errors_of_attempts",
        "失败的尝试所占的比例。这份录制没有关联重试，无法知道其中哪些已被重试挽回。",
    ),
    (
        "term.metric.throttled_of_requests",
        "被服务以 429 或 503 拒绝的请求所占的比例。重试常常让你的代码看不到它们。",
    ),
    (
        "term.stage.queue",
        "发送之前，在客户端里等待并发名额或空闲连接。",
    ),
    ("term.stage.cache", "花在缓存层里的时间。"),
    (
        "term.stage.connect",
        "建立连接：DNS、TCP 和 TLS。复用的连接没有这一步。",
    ),
    ("term.stage.upload", "发送请求和请求体。"),
    (
        "term.stage.server",
        "从请求发完到收到第一个字节：服务端处理的时间，加一次网络往返。",
    ),
    ("term.stage.download", "接收响应体。"),
    ("term.stage.stall", "响应体在等你的代码来读取。"),
    (
        "term.stage.retry",
        "一次尝试被拒绝或失败后，再次尝试之前的等待。",
    ),
    ("term.stage.client", "不在任何请求中、花在你进程里的时间。"),
    ("menu.find", "查找…"),
    ("find.title", "查找"),
    ("find.placeholder", "查找发现、命令或运行"),
    ("find.none", "没有匹配的内容。"),
    ("find.findings", "本次运行的发现"),
    ("find.commands", "命令"),
    ("find.runs", "运行"),
    ("evidence.title", "操作与请求"),
    ("evidence.operations", "操作"),
    ("evidence.requests", "请求"),
    ("evidence.kind", "类型"),
    ("evidence.every_kind", "全部类型"),
    ("evidence.all", "全部"),
    ("evidence.only_failed", "失败"),
    ("evidence.only_throttled", "被限流"),
    ("evidence.only_retried", "重试过"),
    ("evidence.only_dialed", "新建连接"),
    ("evidence.key", "在键中查找"),
    ("evidence.bytes", "字节"),
    ("evidence.attempt", "第几次尝试"),
    ("evidence.outcome", "结果"),
    ("evidence.ok", "成功"),
    ("evidence.failed", "失败"),
    ("evidence.no_answer", "无响应"),
    ("evidence.reading", "正在读取记录行…"),
    ("evidence.count", "{} 行"),
    ("evidence.count_kept", "{} 行（这次运行只保留了一部分操作）"),
    ("evidence.none", "没有符合条件的行。"),
    ("evidence.pick", "选择一行，查看这个操作的每个请求。"),
    ("evidence.no_operation", "发出这个请求的操作没有被保留。"),
    ("evidence.of_finding", "相关记录：{}"),
    ("evidence.show", "在表格中查看全部"),
    ("evidence.hide", "收起表格"),
    ("drill.cell", "{} · {}–{} 的操作"),
    ("drill.api", "{} 请求"),
    ("drill.close", "关闭"),
    ("drill.api_hint", "点击一个 API，列出它的请求。"),
    ("col.verb", "操作类型"),
    ("col.latency", "延迟"),
    ("col.attempts", "尝试次数"),
    ("col.at", "时间"),
    ("col.total", "总耗时"),
    ("col.ttfb_only", "首字节"),
    ("col.code", "错误码"),
    ("col.throttle_share", "占全部限流"),
    ("sig.code", "错误码"),
    ("sig.retry_after", "Retry-After"),
    ("sig.rtt", "rtt"),
    ("sig.min_rtt", "最小 rtt"),
    ("sig.retransmits", "重传"),
    ("sig.server_timing", "Server-Timing"),
    ("sig.tail_cut", "尾部裁剪"),
    ("sig.aborted", "响应体"),
    ("sig.cdn_pop", "边缘节点"),
    ("sig.age", "缓存年龄"),
    ("sig.storage_class", "存储类型"),
    ("sig.encryption", "服务端加密"),
    ("retry.tail_cuts", "Tail-cut 对冲尝试"),
    ("write.skew", "分片长尾 {}×"),
    ("write.complete", "合并完成 p99 {}"),
    ("list.path", "列举"),
    (
        "list.summary",
        "{} 页 / {} 次列举（{} 页/操作）· p50/p99 {} / {}",
    ),
    ("cache.title", "客户端缓存"),
    ("cache.summary", "命中 {}（{}/{} 次查找，均值 {}）"),
    ("operator.save_as_toml", "另存为 op.toml…"),
    ("operator.compare_trials", "对比 A/B 试验"),
    ("operator.stored_proves", "已保存的证明 · {}"),
    // 11.0 图表（C0–C7）。
    ("plot.q_per", "{}（每 {}）"),
    ("chart.fact_throttled", "{} 个区间被限流（共 {} 个）"),
    ("chart.fact_failed", "{} 个区间有失败（共 {} 个）"),
    ("chart.fact_peak", "{} 最高 {}，在 {}"),
    ("chart.fact_marks", "p50 {}，p99 {}，p99.9 {}"),
    ("chart.fact_limit", "上限 {} 个在途请求，介于 {} 与 {} 之间"),
    ("chart.fact_change", "{}（{} 对之后），95 % 区间 {} 至 {}"),
    (
        "forest.heading",
        "各指标的变化（95 % 区间；只有目标指标决定结论）",
    ),
    ("forest.objective", "{}（目标）"),
    ("forest.a11y", "各指标的变化：{}"),
    ("forest.a11y_row_clear", "{} {}，排除了无变化"),
    ("forest.a11y_row_open", "{} {}，包含无变化"),
    ("plot.ttfb_typical", "典型首字节时间"),
    ("plot.queue_fit", "排队拟合，同时服务 {} 个"),
    ("plot.servers", "同时服务 {} 个"),
    (
        "chart.fact_queue",
        "约 {} 的服务时间，同时服务 {} 个：在途 {} 时为 {}",
    ),
    ("plot.ttfb_by_inflight", "按在途请求数的首字节时间"),
    ("plot.dial_p99", "建连 p99 {}"),
    ("chart.fact_dials", "建连 p99 最高 {}"),
    ("plot.cold_connections", "每秒新建连接"),
    ("plot.downloaded", "下载"),
    ("plot.uploaded", "上传"),
    ("plot.cap", "上限 {}"),
    ("plot.bandwidth_dir", "受限方向的带宽"),
    ("plot.segment_rate", "分段速率"),
    ("chart.fact_segments", "{} 个变化点：{}"),
    ("plot.stages_by_api", "各 API 最慢 1 % 的时间花在哪里"),
    ("plot.api_tail", "p99 {} · 最慢 1 % {}"),
    ("plot.api_tail_a11y", "{} 最慢 1 % {}，大部分是 {}"),
    ("plot.stages_by_api_a11y", "各 API 最慢请求的阶段：{}"),
    ("dial.dns", "DNS"),
    ("dial.tcp", "TCP"),
    ("dial.proxy", "代理"),
    ("dial.tls", "TLS"),
    ("plot.never_started", "至少：{} 个未开始"),
    (
        "chart.fact_never_started",
        "{} 的到达从未开始：低于该比例处尾部只是下界",
    ),
    ("compare.stage_change", "各阶段的变化（每个操作）"),
    (
        "compare.stage_change_a11y",
        "相对第一次运行的各阶段变化，{}：{}",
    ),
    (
        "compare.stage_change_note",
        "左：每个操作比第一次运行少用的时间；右：多用的时间。每边只有一次运行，其中含有运行间的噪声。",
    ),
    ("promise.expected", "prove 预期 {} [{}, {}]"),
    ("promise.verified", "验证运行"),
    ("promise.production", "生产环境"),
    ("promise.a11y", "prove 预期 {} {} [{}, {}]；{}"),
    ("promise.a11y_within", "{} 观测到 {}，在区间内"),
    ("promise.a11y_outside", "{} 观测到 {}，在区间外"),
    ("app.toolbar", "工具栏"),
    ("compare.title", "对比的运行"),
    ("compare.improved", "生产变好了"),
    ("compare.by_unit", "按一次业务计"),
    ("compare.unchanged", "生产没有变化"),
    ("compare.worse", "生产变差了"),
    ("compare.not_comparable", "两份录制不可比"),
    (
        "compare.production_note",
        "从较早的录制到较晚的录制，同类相比。这是观测，不是证明：期间其他变化也包含在内。",
    ),
    ("menu.undo_delete", "撤销删除"),
    ("menu.enter_full_screen", "进入全屏幕"),
    ("menu.exit_full_screen", "退出全屏幕"),
    ("preset.small-files", "小文件"),
    ("preset.large-objects", "大对象"),
    ("preset.range-reads", "范围读取"),
    ("preset.list-stat", "列举与 stat"),
    ("preset.lake", "数据湖（Parquet 扫描）"),
    ("preset.dataset", "数据集（按轮次）"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_languages_have_every_key_once() {
        let keys = |t: &'static [(&'static str, &'static str)]| {
            t.iter().map(|(k, _)| *k).collect::<Vec<_>>()
        };
        let (en, zh) = (keys(EN), keys(ZH));
        let mut sorted = en.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), en.len(), "a key twice in EN");
        let missing: Vec<_> = en.iter().filter(|k| !zh.contains(k)).collect();
        let extra: Vec<_> = zh.iter().filter(|k| !en.contains(k)).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "zh missing {missing:?}, extra {extra:?}"
        );
        // The placeholders agree.
        for (k, v) in EN {
            let z = find(Lang::Zh, k).unwrap();
            assert_eq!(v.matches("{}").count(), z.matches("{}").count(), "{k}");
        }
    }

    #[test]
    fn every_key_the_views_use_is_in_the_catalog() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui");
        let mut sources = Vec::new();
        for d in [dir.clone(), dir.join("views")] {
            for e in std::fs::read_dir(d).unwrap() {
                let p = e.unwrap().path();
                if p.extension().is_some_and(|x| x == "rs") {
                    sources.push(std::fs::read_to_string(p).unwrap());
                }
            }
        }
        let mut used = Vec::new();
        for src in &sources {
            for call in ["tr(\"", "fill(\"", "trf(\"", "t(\""] {
                for (i, _) in src.match_indices(call) {
                    // A call of this name, not the end of another (`insert("…`).
                    if src[..i]
                        .chars()
                        .last()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_')
                    {
                        continue;
                    }
                    let part = &src[i + call.len()..];
                    if let Some(k) = part.split('"').next()
                        && k.contains('.')
                        && !k.contains(' ')
                    {
                        used.push(k.to_owned());
                    }
                }
            }
        }
        assert!(used.len() > 50, "{}", used.len());
        let missing: Vec<_> = used
            .iter()
            .filter(|k| find(Lang::En, k).is_none())
            .collect();
        assert!(
            missing.is_empty(),
            "keys missing from the catalog: {missing:?}"
        );
    }

    /// 10.0 P4: in Chinese every finding says what it means in Chinese (9.x showed core's
    /// English cause alone).
    #[test]
    fn every_finding_has_a_chinese_meaning() {
        let missing: Vec<_> = crate::analysis::catalog::codes()
            .into_iter()
            .filter(|c| find(Lang::Zh, &format!("meaning.{c}")).is_none())
            .collect();
        assert!(missing.is_empty(), "no Chinese meaning for {missing:?}");
    }

    /// U9: every evidence value the core labels has a label in both languages (9.3.3 showed
    /// `typical_transfer_ms` in English in the Chinese app: no test enumerated these keys).
    #[test]
    fn every_evidence_key_the_core_labels_is_in_the_catalog() {
        let src = include_str!("../../../oprobe-core/src/model/report.rs");
        let from = src.find("fn evidence_label(").unwrap();
        let table = &src[from..from + src[from..].find("_ => None,").unwrap()];
        let keys: Vec<&str> = table
            .split('"')
            .skip(1)
            .step_by(2)
            .filter(|k| {
                k.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            })
            .collect();
        assert!(keys.len() > 50, "{}", keys.len());
        for lang in [Lang::En, Lang::Zh] {
            let missing: Vec<_> = keys
                .iter()
                .filter(|k| find(lang, &format!("ev.{k}")).is_none())
                .collect();
            assert!(missing.is_empty(), "{lang:?} has no label for {missing:?}");
        }
    }

    #[test]
    fn finding_titles_are_the_catalogs_codes() {
        // A title for every code the findings engine documents, and none for a code it no
        // longer has (the 5.x vestiges).
        let codes = crate::analysis::catalog::codes();
        let titled: Vec<&str> = EN
            .iter()
            .filter_map(|(k, _)| k.strip_prefix("finding."))
            .collect();
        let dead: Vec<_> = titled.iter().filter(|t| !codes.contains(t)).collect();
        let missing: Vec<_> = codes.iter().filter(|c| !titled.contains(c)).collect();
        assert!(
            dead.is_empty(),
            "titles of codes not in the catalog: {dead:?}"
        );
        assert!(missing.is_empty(), "codes without a title: {missing:?}");
    }

    #[test]
    fn languages_parse_and_fill() {
        assert_eq!(Lang::parse("zh_CN.UTF-8"), Some(Lang::Zh));
        assert_eq!(Lang::parse("zh-Hans"), Some(Lang::Zh));
        assert_eq!(Lang::parse("en-US"), Some(Lang::En));
        assert_eq!(Lang::parse("zh-TW"), Some(Lang::Zh));
        assert_eq!(Lang::parse("C"), None);
        set(Lang::Zh);
        assert_eq!(trf("runs.history", &[&3]), "历史 · 3 次运行");
        assert_eq!(finding_title("throttling"), "限流");
        set(Lang::En);
        assert_eq!(finding_title("some_new_code"), "some new code");
    }

    /// Design v11 §9.5: Traditional Chinese reads the Simplified catalog (no third catalog),
    /// not English.
    #[test]
    fn traditional_chinese_reads_the_simplified_catalog() {
        for t in [
            "zh-Hant",
            "zh-TW",
            "zh_TW.UTF-8",
            "zh-HK",
            "zh-MO",
            "zh-Hant-CN",
            "zh",
            "zh-CN",
            "zh-Hans",
            "zh-Hans-HK",
            "zh-SG",
            "zh_CN.UTF-8",
        ] {
            assert_eq!(Lang::parse(t), Some(Lang::Zh), "{t}");
        }
    }

    /// Polish (copy): Chinese says 复制 off macOS and 拷贝 on it, as each platform does; one
    /// spelling of Operator; status words capitalized; a hint names only this platform's
    /// modifier key; no page that no longer exists.
    #[test]
    fn the_copy_follows_the_platform_and_says_one_thing_one_way() {
        set(Lang::Zh);
        for (mac, word, not) in [(false, "复制", "拷贝"), (true, "拷贝", "复制")] {
            set_mac(mac);
            for k in [
                "menu.copy_id",
                "menu.copy_command",
                "setup.copy",
                "operator.copy_rust",
            ] {
                assert!(
                    tr(k).contains(word) && !tr(k).contains(not),
                    "{mac} {k}: {}",
                    tr(k)
                );
            }
        }
        for (k, v) in ZH {
            assert!(!v.contains("算子"), "{k}: {v}");
            assert!(
                !v.contains("operator") || v.contains("operators."),
                "{k}: one spelling, Operator: {v}"
            );
        }
        set(Lang::En);
        assert!(tr("app.running").starts_with('R'));
        for (k, v) in EN {
            assert!(
                !v.contains("from Runs"),
                "{k}: names a page that is gone: {v}"
            );
        }
        for lang in [Lang::En, Lang::Zh] {
            set(lang);
            set_mac(true);
            let mac = tr("compare.none_hint");
            assert!(mac.contains('⌘') && !mac.contains("Ctrl"), "{mac}");
            set_mac(false);
            let other = tr("compare.none_hint");
            assert!(other.contains("Ctrl") && !other.contains('⌘'), "{other}");
        }
        set(Lang::En);
    }
}
