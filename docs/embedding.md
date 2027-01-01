# Profiling production: `oprobe-trace`

`oprobe-trace` is oprobe's instrumentation as one
OpenDAL layer. Add it to the operator your service already uses, and every backend request is
timed by stage and aggregated in bounded memory. Save a `.oprobe` file and open it with
`oprobe show FILE` or in the app, like any run.

It is the only crate oprobe publishes, and it has a semver promise.

**Requirements.** OpenDAL 0.60, 0.59 or 0.58 (`opendal` or `opendal-core`;
[choose the feature](#your-opendal-version)), the Tokio runtime, Rust 1.95 or later (OpenDAL 0.60's own
minimum; the oprobe workbench itself needs 1.97), and, for the `otel` feature, `opentelemetry`
0.33. It is the version OpenDAL 0.60's `opendal-layer-otelmetrics` uses, so one meter provider
feeds both layers. Each OpenTelemetry 0.x minor is a separate crate with its own provider types and
global, and oprobe-trace moves with OpenDAL.
With `opendal-core` alone (no `opendal` facade), install an executor before building operators,
`opendal_executor_tokio::install_default()`: `RetryLayer`'s backoff needs its timer.

## Three lines

```toml
[dependencies]
oprobe-trace = { git = "https://github.com/hxddh/oprobe", tag = "v18.5.0" }
```

`oprobe-trace` is not on crates.io yet: the git dependency above is the one that resolves today
(pin the tag of the release you read this from). Once a release publishes it, the same version
is `oprobe-trace = "1"`.

```rust
let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
let op = Operator::new(builder)?.layer(layer);
handle.save("prod.oprobe")?;          // then: oprobe show prod.oprobe
```

Apply it first, before your other layers (`ConcurrentLimitLayer`, `TailCutLayer`, `RetryLayer`): it
installs the instrumented `HttpTransport` on `OperationContext`, and the layers above it then wrap
it, so HTTP concurrency caps stay in force and every retry is recorded as its own request. The
order matters, and so does a client of your own: see [Where the layer goes](#where-the-layer-goes).
Give OpenDAL's retry layer the handle's notifier, so retries land in the profile's Retries section
(count, backoff, throttling) and the attempts of one call count as one operation:

```rust
let (trace, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
let op = Operator::new(builder)?
    .layer(trace)
    .layer(RetryLayer::new().with_notify(handle.retry_notify()));
```

Without the notifier every attempt is an operation of its own, and retries are not counted.
When you use a local cache layer (`CacheLayer`), wrap it with `handle.cache_layer()`
so cache hits, hit bytes and lookup latency are recorded in `snapshot.cache` and `snapshot.bytes`:

```rust
let op = op.layer(cache_layer).layer(handle.cache_layer());
```

## Your OpenDAL version

oprobe-trace builds against one OpenDAL minor, 0.60 by default. For another, turn the default off:

```toml
oprobe-trace = { git = "https://github.com/hxddh/oprobe", tag = "v18.5.0", default-features = false, features = ["opendal-0-59"] }
```

`opendal-0-58`, `opendal-0-59` and `opendal-0-60` are exclusive: with none or two of them the build
stops and says so. The wrong one shows up as trait errors about `Layer` or `Service`. The same
tests run on all three. (Redirects are followed as each OpenDAL does it: 0.58 leaves them to the
HTTP client.)

The file records the minor (`service.opendal`), and a remedy keeps to what that OpenDAL has: `CacheLayer` came with 0.60,
as did string configuration, and the `TailCutLayer` of 0.58 and 0.59 cuts nothing in its first 10 s. Changes are proved on oprobe's own 0.60.

## Build a layer once

Some layers work by what they have counted or learnt, and keep it in themselves: `TailCutLayer` the latencies its deadline comes
from, `ConcurrentLimitLayer` its permits, `ThrottleLayer` the bytes it let through, `CacheLayer` what it cached (and oprobe-trace
what it recorded). Their clones share it. An application or library that builds an operator for each file or request, and the
layers with it, has as many limits as operators, each of its own, and a tail cut that never sees enough requests to cut one: the
change is in the code and does nothing. Keep the layers, and give each operator a clone:

```rust
use std::sync::OnceLock;
use opendal::layers::{ConcurrentLimitLayer, RetryLayer, TailCutLayer};

struct Layers {
    trace: oprobe_trace::TraceLayer,
    handle: oprobe_trace::Handle,
    limit: ConcurrentLimitLayer,
    cut: TailCutLayer,
}

fn layers() -> &'static Layers {
    static LAYERS: OnceLock<Layers> = OnceLock::new();
    LAYERS.get_or_init(|| {
        let (trace, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
        let limit = ConcurrentLimitLayer::new(1024).with_http_concurrent_limit(16);
        Layers { trace, handle, limit, cut: TailCutLayer::new() }
    })
}

/// Called for every file.
fn operator(bucket: &str) -> opendal::Result<opendal::Operator> {
    let l = layers();
    Ok(opendal::Operator::new(opendal::services::S3::default().bucket(bucket))?
        .layer(l.trace.clone())
        .layer(l.limit.clone())
        .layer(l.cut.clone())
        .layer(RetryLayer::new().with_notify(l.handle.retry_notify())))
}
```

`RetryLayer` and `TimeoutLayer` hold nothing and may be built each time.

## Where the layer goes

DNS, TCP, TLS and connection statistics can only be measured from inside the HTTP client. So by
default the layer brings its own client (built like OpenDAL's default one) and **replaces the
HTTP transport installed on the operator**. OpenDAL composes transports in the order of the
`.layer(...)` calls: each layer receives the transport the layers before it left, and wraps or
replaces it. Two things follow:

- **Layers that wrap the transport go after the trace layer.**
  `ConcurrentLimitLayer::with_http_concurrent_limit` added *after* the trace layer wraps the
  instrumented client and limits it. Added *before*, it wraps a transport the trace layer then
  replaces, and silently stops limiting. Add `handle.queue_layer()` last, and the time requests
  wait for the limiter is their `queue` stage:

  ```rust
  let op = Operator::new(builder)?
      .layer(trace)                                                   // first
      .layer(ConcurrentLimitLayer::new(64).with_http_concurrent_limit(16))
      .layer(RetryLayer::new().with_notify(handle.retry_notify()))
      .layer(handle.queue_layer());                                   // last
  ```

- **A client of your own is not used.** A transport you installed with
  `Operator::with_context(OperationContext::new().with_http_transport(..))`, or the process
  default of `HttpTransporter::install_default`, is replaced too, with its proxy, TLS roots,
  timeouts and pool settings. Either say the same on `Config` (`proxy`, `extra_ca_pem`,
  `http_version`, `keep_alive`, `max_inflight`; see [Configuration](#configuration)), or keep your
  client:

```rust
let cfg = oprobe_trace::Config::default().keep_http_transport(true);
let (trace, handle) = oprobe_trace::layer(cfg);
let op = Operator::new(builder)?
    .with_context(OperationContext::new().with_http_transport(my_client))
    .layer(ConcurrentLimitLayer::new(64).with_http_concurrent_limit(16)) // before or after: both work
    .layer(trace);
```

With **`keep_http_transport(true)`** the layer wraps the installed transport instead of replacing
it: your client, and every limiter beneath the trace layer, carries the requests unchanged,
wherever the layer sits. The layer then sees each request from outside:

| | the instrumented client (default) | `keep_http_transport(true)` |
|---|---|---|
| queue, time to first byte, body, consumer stall | yes | yes |
| status, bytes, request IDs, provider error codes, retries, operations | yes | yes |
| DNS, TCP, proxy and TLS time, upload send time | yes | no: part of the time to first byte |
| connections: reuse, dials, TLS details, kernel TCP statistics | yes | no |
| your proxy, TLS roots, timeouts, pool | no: set them on `Config` | yes |

`format!("{trace:?}")` says which one a layer does (`http_transport: "replaced by the
instrumented client"` or `"the installed transport, observed"`).

Each step of the integration adds signals; the smallest one changes no client:

| integration | operations, requests, stages, status, bytes | DNS/TCP/TLS, connections | retries counted, attempts linked |
|---|---|---|---|
| `.layer(trace)` with `keep_http_transport(true)` | yes | no | no |
| `.layer(trace)` (the instrumented client) | yes | yes | no |
| either, plus `RetryLayer::with_notify(handle.retry_notify())` | yes | as above | yes |
| `oprobe_trace::register(config)`, for an operator built from [OpenDAL 0.60's string configuration](#say-how-your-operator-is-built) | yes | as above | yes |

Without `retry_notify`, every attempt of a retried call is an operation of its own (a retried
failure is a failed operation) and `retries_count` stays 0. A trace says so:
`resilience.retry_linking` is `"unlinked"`, and `oprobe show FILE` prints how to link them.

What was not observed is not reported as a number. With `keep_http_transport(true)`:
- `Snapshot::connections` counts the requests by protocol, and nothing else:
  `connections.observed()` is false, and `dialed`, `reused_requests` and `reuse_ratio` say nothing. `oprobe show FILE` prints
  `dials not observed · reuse not observed`.
- The file's `service` says `"http_transport": "installed"` and leaves out `http_version` and
  `keep_alive`, which describe the instrumented client (the client is yours).
- A request row has `conn_id` 0, and its time to first byte includes connecting and sending the
  body: a slow upload shows as a long `ttfb`, not as a slow server.

## What you get

Every OpenDAL call is one **operation**, linked to the backend requests it issued, as in a run
oprobe drives: `stat`, `read.full` / `read.range` (one `open` until its stream ends, or one ranged
read), `write` / `write.multipart` (the writer's life), `list`, `delete` (a batch), `copy`,
`compose`, `rename`, `restore`, `create_dir`. The ranges of one `fetch`, or of one chunked read,
count as one read, as long as they come one after another in the object or at once without
overlapping. A read of an earlier part of the object once the last one returned (an index after its
footer) is a read of its own, and so is one through a shared `Reader` that asks for bytes another
one asked for. (Reads of different ranges at the same time look like the parts of one: give each
task its own `Reader` to tell them apart.) So a trace has verbs, operation latency and where its
time went (queue, backend, retry, client), the slowest operations with their requests, hot keys and
prefixes, size buckets, cold and warm reads, and over-read. A call your code drops (a timeout, a
cancelled future) is recorded as `cancelled`; one dropped while it waits to be retried is counted
when its labelled unit of work ends, or else not at all. The requests of the service's own signer
(tokens from ECS, IMDS, STS, OAuth) are `Control` requests of no operation: they count in no
operation's requests or bytes, and what waited for them shows it as backend time. Keys are recorded
hashed: see [The file](#the-file).

- **`handle.snapshot()`**: a `Snapshot` with the aggregates so far: per storage API and stage
  (queue, connect, send, TTFB, body, stall; count, mean, p50/p90/p99/p99.9/max), per verb,
  connection reuse and dial times, retries and status codes, bytes, a timeline. Aggregates are
  exact.
- **`handle.save(path)`**: a `.oprobe` profile: the snapshot plus a sample of whole operations
  with their requests (failed, throttled and slowest ones are always kept, within
  `Config::max_rows`). The rows saved are moved out of memory, so periodic saves hold the
  operations of each period; the aggregates are cumulative. `snapshot.save(path)` writes the
  aggregates alone.
  A save blocks while it writes the file: from async code, call it in
  `tokio::task::spawn_blocking`.
- **`handle.save_and_reset(path)`**: the same, then a fresh window: the aggregates start again
  from zero (atomically with the snapshot), so hourly files are hourly profiles.
- A save that cannot be written (a missing directory, a directory, no permission, a disk
  without room for the file) fails before it takes anything: the rows and the window stay in
  memory for the next save. The file's room is reserved first, and the file appears whole or
  not at all.
- **`Config::record_workload(max_ops)`** (off by default): the file also records the workload
  itself, so that [`oprobe run OPERATOR --replay FILE`](#recording-the-workload) can issue it
  again.
- <a id="labels"></a>**`oprobe_trace::label(name, future)`**: each call is one **unit of work**, what somebody waits for:

  ```rust
  let rows = oprobe_trace::label("scan", scan(&op, &file)).await?;
  ```

  `oprobe show FILE` then says how long a unit takes (p50, p99), its operations and requests, how many
  ran one after another, and how much of its time was with the storage. It draws the order of the operations
  in one unit, says how many units **one slow operation held up** and for how long (an operation is slow at 3 times
  its label's typical one or more, and holds a unit up when it is a third of the unit's time or more), and points out reads sent only after another read had ended
  (`serial_reads`): they *may* be able to run at once; whether a read needed the one before it, only
  you know. Two traces are [compared](concepts.md#before-and-after-a-deployment) by unit, and a
  [replay](#recording-the-workload) keeps the order inside each. `--by label` splits the storage time.

  Put it around the smallest thing somebody waits for (a scan, a request), not around a worker's
  loop. An inner label names its operations, which count in the units around it too. A future you
  spawn starts without a label: wrap it in `oprobe_trace::same_label(future)`. (OpenDAL's own
  concurrent reads need nothing; for an engine that spawns, see [DataFusion](#datafusion-and-other-engines).) A label is part of the file as you wrote it (at most 64
  characters): name a kind of work, not a customer or a key. When 5 % of the operations or more ran outside every label, the
  profile says so: they are in no unit of work. A profile tells 64 labels apart; it
  counts the operations of the rest as `(other)`, and does not measure their units.
- **Client stalls**: the layer notices when the process itself stood still for 100 ms or more (a
  frozen container, a paused VM, a blocked runtime): `client.stalled_ms` in the snapshot, a
  warning in the profile, and the stall on the timeline. Latencies measured across one are the
  client's, not the service's. The layer's own HTTP client is what watches: not `memory`, `fs`, an
  operator that keeps its own transport, or `keep_alive(false)`.
- **`Exporter`**: called for every request as it completes, on the request path (keep it cheap). A
  hook may use the `Handle`: the layer holds no lock while it runs.

```rust
struct Slow;
impl oprobe_trace::Exporter for Slow {
    fn on_request(&self, r: &oprobe_trace::RequestRecord) {
        if r.timing.ttfb_us > 500_000 {
            eprintln!("slow {} {} ttfb {} ms", r.method, r.api.label(), r.timing.ttfb_us / 1000);
        }
    }
}
let cfg = oprobe_trace::Config::default().exporter(std::sync::Arc::new(Slow));
```

- **OpenTelemetry** (feature `otel`, `opentelemetry` 0.33): `oprobe_trace::otel::config(&meter)`
  records eight instruments (durations in seconds, sizes in bytes). The set is fixed: it
  covers the HTTP requests beneath OpenDAL, and the rest of monitoring is OpenDAL's own metrics
  layers'.
  - `http.client.request.duration`, the standard metric of the HTTP semantic conventions:
    **exactly once per HTTP request**, with standard attributes only (`http.request.method`,
    `server.address`, `server.port`, and `http.response.status_code`,
    `network.protocol.version`, `error.type` when they apply). Its count is the number of
    requests, as any HTTP dashboard assumes.
  - `oprobe.http.client.request.stage.duration`: where each request's time went, once per stage
    that took time. `oprobe.stage` is `queue`, `dns`, `tcp`, `proxy`, `tls`, `send`, `ttfb`,
    `body` or `stall` (they add up to the request's duration); it also carries `oprobe.api`,
    `http.request.method`, `http.response.status_code` and OpenDAL's own metric labels
    (`scheme`, `namespace`, `root`, `operation`), so its series join
    `opendal-layer-otelmetrics`'. `scheme`, `namespace` and `root` are those of the operator
    that issued the request: a layer cloned onto several operators labels each one's requests
    with its own. Your own `Exporter` reads the same
    from `RequestRecord::service`.
  - `http.client.request.body.size` and `http.client.response.body.size` (bytes): the
    standard body-size metrics, with the attributes of `http.client.request.duration`.
  - `oprobe.http.client.retries` (a counter) and `oprobe.http.client.retry.backoff.duration`
    (seconds): each retry a `RetryLayer` with `handle.retry_notify()` makes, by
    `oprobe.retry.reason`: `throttled` (429/503), `server_error`, `timeout`, `tail_cut`,
    `network` or `other`. Your own `Exporter` hears them in `on_retry`.
  - `http.client.active_requests` (an up-down counter): the HTTP requests in flight now,
    by `http.request.method`, `server.address` and `server.port`: the live count behind the
    in-flight ceiling oprobe fits. A request waiting for its `max_inflight` permit is not in
    flight yet. Your own `Exporter` hears each request's
    start and end in `on_request_start` and `on_request_end` (exactly one end per start, however
    the request ends), with a record already redacted, as every hook's is.
  - `oprobe.client.stall.duration` (seconds): each time the process itself stood still for
    100 ms or more, without attributes. Your own `Exporter` hears it in `on_client_stall`. Set it
    beside a latency spike before you look at the service.

  Backend calls of `memory` and `fs` are not HTTP requests and are in neither. Operation
  durations and cache metrics are not repeated: use OpenDAL's own metrics layers for them.

## Configuration

`Config` is a builder; every setting has the default OpenDAL's own client has:

| Method | Default | Meaning |
|---|---|---|
| `max_rows(n)` | 10 000 | request rows kept in memory (aggregates are exact regardless; 0 keeps aggregates only) |
| `http_version(v)` | `HttpVersion::Auto` | `Auto` (HTTP/1.1, as OpenDAL), `H1` or `H2` |
| `keep_alive(on)` | true | reuse connections |
| `max_inflight(n)` | unlimited | cap concurrent HTTP requests; waiting shows as `queue` |
| `extra_ca_pem(pem)` | none | trust an extra PEM bundle besides the system and WebPKI roots |
| `insecure_skip_verify(on)` | false | skip certificate verification (development only) |
| `proxy(Some(url) \| None)` | the environment | an explicit `http://` proxy, or none |
| `https(on)` | true | selects `HTTPS_PROXY` over `HTTP_PROXY` |
| `tcp_info(on)` | true | read kernel TCP statistics at the end of each request (Linux, macOS) |
| `keep_http_transport(on)` | false | wrap the operator's own HTTP transport instead of replacing it ([Where the layer goes](#where-the-layer-goes)); the client settings above then do not apply, `max_inflight` does |
| `record_workload(n)` | 0 | also record what the application asked for ([Recording the workload](#recording-the-workload)) |
| `declare_uri(uri)` | none | the same, from what `Operator::from_uri` gets (OpenDAL 0.60) |
| `declare(path, value)` | none | say how your operator is built ([Say how your operator is built](#say-how-your-operator-is-built)) |
| `exporter(e)` | none | your `Exporter` |

`handle.transport_error()` says why HTTP requests are not instrumented, if the transport could not
be built (an invalid proxy URL, a CA bundle that does not parse). The operator keeps working; only
in-process services (`memory`, `fs`) are observed then.

## How it works

For HTTP services the layer replaces the operator's `HttpTransport` with OpenDAL's own reqwest client
(rustls with aws-lc-rs, the same pool defaults: no connect timeout, unlimited idle connections per
host, 90 s idle timeout), observed through reqwest's public extension points: a timed DNS resolver,
a connector layer that times each dial, a TLS session store that timestamps the ClientHello, and a
body wrapper that times the transfer and your code's consumption. Nothing is decrypted or
proxied. For `memory` and `fs` it records one request per backend call.

A connection's dial belongs to the request that started it: that request is the connection's
cold one, whichever request is answered first on a shared HTTP/2 connection; a request that
waited for another's dial shows the wait as queue time (`detail.dial_wait_us`). A dial whose
request went elsewhere is a connection nobody waited for: counted, charged to no request.
Kernel TCP statistics are read at the end of each request, and the connection's retransmits
since the previous reading are charged to the requests in flight on it, so
`detail.retrans_count` adds up to the connection's count and no retransmit is charged twice:
- to the requests that are **sending a body**, when there are any (what a client retransmits
  is what it sends): an upload is charged its own retransmits, not the small GET that ends
  beside it on a shared HTTP/2 connection;
- else evenly to all of them (on HTTP/1.1 that is the one request).

A request counts as sending from the moment the transport can tell which connection carries
its body: with one upload in flight, the only connection alive, or, once the body is handed
to the kernel, the only one with unsent bytes in its send queue. With several uploads in
flight it cannot, and an upload joins at its response headers; a request that ends on the
same HTTP/2 connection before that is charged the upload's retransmits so far. An upload that
fails or is cancelled before any response carries the retransmits of its connection when that
connection was known.

The socket of a new connection is looked up on the runtime's blocking pool (one scan of the
descriptor table answers every connection dialed meanwhile), never on a worker thread, and no
request waits for it: a request reads the answer when its response headers arrive and again
when it ends. A request that ends before the lookup answered (the first request of a
connection, when the blocking pool is busy) has no kernel statistics; what its connection sent
and retransmitted counts with the connection's next request. Connection ids (`conn_id`) number
the client's connections in the order they were dialed, from 1.

A response OpenDAL cannot use (a `Content-Encoding` or `Content-Length` that does not parse)
fails the operation and is recorded as a failed request, not to be retried.

Above the transport, the layer wraps the service: each call runs in an operation scope that the
transport (and OpenDAL's background tasks, through a scope-propagating executor) reports its
requests to. The memory stays bounded however long the process lives: rows are sampled within
`Config::max_rows`, and past about 2 000 intervals the oldest timeline intervals are merged in
pairs (a month-long trace keeps under 2 000 intervals, the recent ones at full resolution).

`oprobe show FILE` marks the report `run.source = "trace"` and shows `production trace` instead
of a workload. Its findings are `errors`, `throttling` (and `rate_limit`, `key_limit`),
`hung_requests`, `tail_stragglers`, `cold_connections`, and, from the operations,
`small_ranges`, `slow_multipart` (when the operations issued their requests one after another),
`repeated_reads` and, when you [label](#labels) your work, `serial_reads`. The ones that need a load oprobe varied or its own client are not:
`bandwidth_cap` and `client_bound`. `show FILE --detail` and the app draw the same charts as for a
run. `oprobe prove` needs trials, which a trace alone cannot run: prove a run that repeats the
traffic. With [`Config::record_workload`](#recording-the-workload) that is `oprobe run URL --replay
FILE`, the application's own operations. Without it, the trace's findings name a run like it
(`oprobe run OPERATOR -c N --object-size S --set mix=… --set access=hotset:F/P`), a workload like the
trace's (its operation mix, range and write sizes, its hot keys when it found one, its
concurrency), and the app's **Reproduce This Workload** opens it in New Run.

## Overhead

```bash
cargo bench -p oprobe-trace --bench overhead              # ~10 s
cargo bench -p oprobe-trace --bench overhead -- --quick   # ~1 s, runs in CI
```

The bench runs the same operations on a plain operator and on a traced one, interleaved, and
reports the median difference per operation: on `memory://`, and over HTTP against a local server
(OpenDAL's `http` service: OpenDAL's own reqwest client against the layer's instrumented one).
The budget is **2 µs per operation** for the layer's bookkeeping, measured on `memory://`; the
bench fails above it. On a 4-core Linux VM (busy with other builds):

```text
oprobe-trace overhead on memory:// (31 rounds × 50000 ops)
  plain OpenDAL         1.032 µs/op
  with oprobe-trace     2.363 µs/op
  overhead              1.322 µs/op  (p10 1.119, p90 1.547; budget 2 µs)
oprobe-trace overhead over HTTP on loopback (31 rounds × 4000 ops)
  plain OpenDAL        19.874 µs/op
  with oprobe-trace    25.222 µs/op
  overhead              5.167 µs/op  (p10 0.979, p90 8.327)
```

`memory://` is the worst case: its backend call costs well under a microsecond, so the difference
is all bookkeeping (an operation and its request). Over HTTP the transport's hooks add a few
microseconds to a request; against object storage, where a request takes milliseconds, the layer
is lost in the noise.

## Stability

oprobe-trace has its own version line from 1.0 (it followed oprobe's version through 10.x). Within
a major version the API documented on docs.rs is stable: changes are additive. A trace file names
its format, and oprobe reads its own and the one before: oprobe-trace 1.x writes
`oprobe.trace/11`, and oprobe 11 opens those and the `oprobe.trace/10` files of oprobe-trace 10.x
(a checked-in 10.1 trace is tested), and refuses older formats with a hint. Public structs and enums are `#[non_exhaustive]`,
so read fields freely but build `Config` with its methods. The `__internal` feature exists for the
oprobe binary and has no semver promise; do not enable it.

## Recording the workload

A sample of operations explains a profile; it is not a workload. To prove a remedy on what your
application really does, record it:

```rust
let cfg = oprobe_trace::Config::default().record_workload(200_000);
```

Every operation of the window, up to that many, is kept in order: when it started, its verb, the
ranges it asked for, its bytes, its latency and its number of requests (about 150 bytes each, in
memory until the save). The ranges are those OpenDAL asks the layer for: of one vectored read, those
closer than the reader's `gap` (1 MiB unless you set it) are already merged. Objects are numbered by first use: the file says that operation 7 read the object
operation 3 did, never which. The log starts at the window's start, so a `save_and_reset` before
the busy period, then one after it, records that period. The log is replayed up to where it is
complete: the first operation it misses, because the bound was reached or because it was still
running at the save. Save once the operations of the period are done.

```sh
oprobe show prod.oprobe                                  # what it found
oprobe run s3://test-bucket/x --replay prod.oprobe       # the same operations, on generated objects
oprobe prove last                                        # its remedy, on that workload
```

The replay says whether it did the recorded work, and `prove` refuses one that did not. The same work in another time, because the
test service is farther than production's or lacks one of its faults, is proved on, and the result says that its numbers are
the test environment's ([CLI](cli.md#oprobe-run-operator)).

**Units of work.** Each [labelled](#labels) unit starts when it was recorded to, and inside it an
operation starts when the one it followed has ended, after the recorded gap: a faster request makes
the unit faster, as in your application. Your own time between operations is replayed as it was.

An application that starts a unit when another is done (a worker's loop, one query after another) is recognised from the
recording, and replayed so: a faster unit brings the next one sooner, a slower one later, and the service gets
what your application would give it. The replay says `each after another as in the application`, and the app's chart of units in progress says which of
the two yours is.

With 10 units or more that hold 80 % of the operations' time, the replay is compared with the recording, and a
remedy proved, on how long a *unit* takes; with fewer, on the operations, and oprobe says how long to record. A trial of a proof takes at least 15 units, and as many
as it needs to know their mean within 10 %.

### Say how your operator is built

OpenDAL does not tell a layer what the others are. Say it, in the paths of [`op.toml`](operator.md):

```rust
let cfg = oprobe_trace::Config::default()
    .record_workload(200_000)
    .declare("layers.retry.max_times", 5)
    .declare("layers.retry.jitter", true)
    .declare("layers.concurrent_limit.http", 32)
    .declare("read.concurrent", 4);
```

`oprobe run URL --replay FILE` starts from these settings (`--set` changes them), so a remedy is a change of what
production runs. Name every layer you use, with each setting that is not OpenDAL's default: a layer you do not name is off. An operator with no
layer at all declares `("layers.retry", "off")`. Only `layers.*`, `read.*` and `write.*` values are written to
the file. When OPERATOR is an `op.toml` or a name, that file says how the operator is built, not the trace. Without
a declaration, oprobe warns that it starts from OpenDAL's defaults.

**An operator built from OpenDAL 0.60's string configuration** (`Operator::from_uri`, `via_iter`) says it in one
call. Pass the same text, and `register` the layer, which lets the configuration place it by name:

```rust
let uri = "s3://my-bucket?layers=oprobe_trace,timeout,retry&layer.retry.max_times=5";
let handle = oprobe_trace::register(oprobe_trace::Config::default().declare_uri(uri));
let op = Operator::from_uri(uri)?;      // via_iter("s3", options): declare_uri(("s3://", options))
```

`layers` lists them inner to outer, so `oprobe_trace` comes first ([why](#where-the-layer-goes)). Only `layers`
and `layer.*` are read, never the service's own options; an option left out is OpenDAL's default. How the
application reads and writes (`read.*`, `write.*`) is still `declare`'s to say. A layer oprobe does not have, such
as `hedge`, is named when the file is replayed: the replay runs without it. `register` also gives the registry's `retry` the notifier that counts an operation's retries as its own; it builds the same
`RetryLayer` from the same options. If your application registers a `retry` of its own, call `register` first and give yours
`handle.retry_notify()`. `prove` prints a proven change
of layers in the same form.

## DataFusion and other engines

**DataFusion** spawns its scans. One hook of its own makes them count in the query that started them:

```rust
struct Follow;
impl datafusion::common::runtime::JoinSetTracer for Follow {
    fn trace_future(&self, f: BoxFuture<'static, Box<dyn Any + Send>>) -> BoxFuture<'static, Box<dyn Any + Send>> {
        Box::pin(oprobe_trace::same_label(f))
    }
    fn trace_block(&self, f: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>) -> Box<dyn FnOnce() -> Box<dyn Any + Send> + Send> {
        f
    }
}
datafusion::common::runtime::set_join_set_tracer(&Follow)?;

ctx.register_object_store(&url, Arc::new(object_store_opendal::OpendalStore::new(op)));
let rows = oprobe_trace::label("daily report", async { ctx.sql(sql).await?.collect().await }).await?;
```

`tests/datafusion` in the repository does exactly this, and CI holds the whole loop to it, for slow answers, a limit on requests in flight and failing requests met by queries, and
the first two met by a table's rewrite: what DataFusion does is recorded and replayed, a change is proved on the replay, and the same change in
DataFusion has to gain what was proved, within 15 % of a round's time.

**iceberg-rust** (0.11) builds its operators inside `iceberg-storage-opendal`, with a timeout and a retry layer, and takes no
layer from outside: it cannot be traced as it is. What works without a change to it is a `StorageFactory` of your own
for its `FileIO`, over an operator you build. It asks its storage for an operator for every file it opens, so
[build the layers once](#build-a-layer-once); it also spawns tasks, which start [without a label](#labels).

## The file

`oprobe.trace/11` is one JSON document, readable without oprobe:

```text
{ "format": "oprobe.trace/11", "oprobe_trace_version": "1.0.0", "created_at": "…",
  "service": { "scheme": "s3", "name": "my-bucket", "root": "/data/", "http_version": "auto", "keep_alive": true },
  "snapshot": { … }, "rows": { "ops": [ … ], "reqs": [ … ], "info": { … }, "sampling": { … } } }
```

`service` is the OpenDAL service the layer was applied to: its scheme, name (the bucket or
container), root, client posture (`http_version`, `keep_alive`, `max_inflight_count`), the OpenDAL minor (`opendal`) and what you
[declared](#say-how-your-operator-is-built), with no credentials or options. A bare `snapshot.save` has neither `service` nor `rows`.
`rows.ops` are the operations (each carrying its exact sampling `weight` when thinned); each
request row names its operation (`op_id`), its strongly typed storage `api`, the length of the
byte range it asked for (`detail.range_bytes`) and, when it failed, its class
(`storage.condition_not_match`, `storage.already_exists`, `storage.conflict`,
`storage.range_not_satisfied`, `storage.throttled`, …) and whether the failure is temporary
(`detail.temporary`).

**Keys are hashed.** An operation's `key` is its first path segment (at most 32 bytes) and a
48-bit hash of the whole key: `logs/2026/11/a.parquet` is recorded as `logs/#3f2a…`. Prefixes and
hot keys still slice the traffic, and repeated reads are still told apart, but the file never
holds a key: an error text has every path it names hashed the same way (OpenDAL's `path`,
`from`, `to` and `source`, and a key in a URL, however the service encoded it). Request IDs and remote addresses can be in it; credentials never are: an error
text loses the credentials of every URL in it (`user:password@`, the signature of a presigned
URL, an SAS `sig`, STS and access tokens) when it is recorded, before any exporter, snapshot or
file sees it, and the errors the instrumented client returns to your code quote URLs the same
way. Treat a profile like a log file before you paste it into an issue.
