# Reading the profile

A profile comes in three shapes:

| | Command | For |
|---|---|---|
| The brief | `oprobe run …` (default output) | the answer: the verdict, at most three findings, the next command |
| The profile | `oprobe show [RUN\|FILE] [--detail] [--by stage\|api\|conn]` | the terminal, logs, issues |
| JSON | `-o json` on any command | scripts and agents ([`schemas/report.json`](../schemas/report.json)) |

The app's Profile view shows the same sections with charts ([app](app.md)).

## The brief

```text
[Attention] 2.4% of HeadObject, 2.4% of PutObject and 2.6% of GetObject requests wait far longer for
  the server's first byte than their peers (stragglers).
  lab://demo · small-files · 8.0 s · run 20261123-135409-4b57
  ▲ 1 tail_stragglers (high confidence) — 2.4% of HeadObject, 2.4% of PutObject and 2.6% of
      GetObject requests wait far longer for the server's first byte than their peers (stragglers).
      33 HeadObject stragglers wait ~260ms for the first byte against ~9.48ms for a typical
      HeadObject; 100 PutObject stragglers wait ~260ms for the first byte against ~9.55ms for a
      typical PutObject; 214 GetObject stragglers wait ~260ms for the first byte against ~9.54ms for
      a typical GetObject; operation p50 9.65ms · p99 261ms
      remedy: layers.tail_cut + layers.retry.min_delay — re-issue requests far slower than their
        peers, after a short retry backoff (TailCutLayer + RetryLayer::with_min_delay)
      next: oprobe prove 20261123-135409-4b57 tail_stragglers
  1733.6 ops/s · 97.6 MiB/s · p50 9.65ms · p99 261ms · errors 0.00%
  full profile: oprobe show 20261123-135409-4b57 --detail · terms: https://github.com/hxddh/oprobe/blob/v18.4.0/docs/concepts.md#glossary
```

(`oprobe demo`; your numbers differ from run to run.)

- **The badge** is the verdict level: **OK**, **Review** (worth a look: informational
  findings, a partial run), **Attention** (warning findings), **Critical** (critical findings).
  JSON carries the same levels as `ok`, `review`, `attention`, `critical`.
- **The headline** says what bounds the operator on this workload: throttling, the server's
  latency, the network (connect, upload, download), queueing in the client, or the client itself.
- **Findings**: at most three, most severe first. Each has its code, the evidence in one line,
  its confidence, and the remedy as an `op.toml` path, with no number: only `prove` sizes a
  change.
- **Key numbers**: goodput (successful operations per second), throughput, latency percentiles.
- **Next**: `oprobe prove RUN`, which tries every remedy and proves the whole operator; each
  finding's `next` proves its remedy alone. Once a remedy is proved, the finding's `next` is the run that verifies it (the changed or saved
  operator on this workload); once a run of the proven operator matches the proof
  ("verified: matches the proof"), the findings whose remedy it already runs say so
  (`applied in this run (…): what is left is the service's`) and nothing is proved again.

## The profile

`oprobe show` prints these sections (`--detail` adds every column, the per-second timeline,
the configuration and the five slowest operations):

| Section | What it tells you |
|---|---|
| header | run id, operator, workload, window, concurrency, start time |
| verdict | the badge and where the time went, in one sentence |
| key numbers | goodput and throughput, latency p50/p99/p99.9/max, failed operations, throttled responses, and one **resilience** line: retries, time spent waiting between attempts, 429/503, the 5xx/4xx/network split and the top failure classes (the app's Retries section) |
| findings | every finding: code, cause, evidence, confidence, remedy |
| where the time goes | each operation's wall time split into stages (below) |
| operations | per workload verb: count, ops/s, p50, p99, max, requests per operation, errors (`--detail`: MiB/s, retries, throttled share) |
| backend requests | per storage API (`GetObject`, `PutObject`, …): count, share on warm connections, TTFB and total p50/p99, bytes down/up, status codes (`--detail`: every stage's p50/p99); and, for a run that wrote, a **writes** line: the multipart part size OpenDAL used (and the requested `write.chunk` and the service's part-size limits when it was clamped) and the parts uploaded with their mean size — the knobs `prove` sizes for `slow_multipart` |
| connections | HTTP version, TLS, the connections dialed during the warm-up and in the window, reuse, peak in-flight requests, dial time per phase (proxy CONNECT included), and a **tcp** line from the kernel: the minimum rtt (the network's own round trip) and the smoothed rtt p50/p99 (which on a fast network includes the server's delay and delayed acknowledgements), connections that retransmitted, the share of sending time limited by the peer's receive window or the local send buffer, the delivery rate. High rtt or retransmits point at the network; a clean network with a high TTFB points at the server. `--detail` adds the TLS handshakes (resumed share, HelloRetryRequests) and the cold start (dials and first operations before the warm-up absorbed them) |
| bytes | logical vs backend bytes, read amplification, over-read, requests per operation, cache hits, and the bytes on the wire (from the kernel's per-connection counters, when they were read) |
| slowest operations | the five worst operations request by request (waterfalls), with what each request recorded beyond its stages (below) and, with `--detail`, their async call stacks |
| self | the profiler's own health: scheduling lag, CPU, whether the client was saturated |
| cleanup | test data removed (verified), or what is left |

`--detail` also adds, per interval of the timeline, retries, new connections and the client's
CPU (percent of one core), and the first read and re-reads of a key to SPREAD (object sizes as
ranges; a column no row has, such as a hot key's errors, is left out). The timeline ends with
the measured window. What the operations still running did after it is in no row but on a line
below them (in the JSON report, the last interval's `drain`: its counts hold these events, so
the timeline adds up to the totals, and its rates do not).

`--by stage` sums the requests' time per stage, `--by api` per storage API, `--by conn` per
connection (cold and warm, per remote address). A request belongs to the stage it spent most of
its time in, and the stages have one name everywhere (the groups of `--by stage`, the tail
split, the waterfalls, the report's fields): `queue`, `connect`, `send`, `ttfb`, `body`,
`stall`. Up to 9.2 `--by stage` and the waterfalls called the `body` stage `transfer`. `--by stage` also gives each stage's p50/p99
per API and, when the requests recorded them, the request signals below. Its last row,
`retry backoff`, is the time operations waited between their attempts, which no request spent
(its counts read `-`, its latencies are per operation that waited): every share of `--by
stage` is of the requests' time and that wait together, so a throttled run's backoff shows
there as it does under "where the time goes".

### What the charts say

`show --detail`, `show -o json` (`insight`) and the app's Profile show the same numbers, for a
run and for a production trace. `*` marks a point read from fewer than 10 rows: a hint. What was
not observed is left out, never 0.

| Section | The question it answers |
|---|---|
| where each latency band's time goes | what the slow operations wait for that the fast ones do not: the mean operation of each band (up to p50, p50–p90, p90–p99, p99–p99.9, beyond), split into stages that add up to it |
| operations in each stage | how the time changed over the run: the average number of operations in each stage per interval; the stages add up to the operations in flight |
| what more requests in flight buy | requests served per second and the median TTFB at each number of requests in flight that the run held. The knee is the fewest that give 90 % of the best rate, when an answer takes longer past it; when the rate still rises at the most, it says so; and when the run cannot tell (too few levels, or requests of too different times), it says that |
| wait and transfer by request size | the median wait and transfer time per request size, and the rate of one stream: long waits and short transfers favour larger or concurrent ranges |
| efficiency and headroom | operations that succeeded at the first attempt, requests and bytes that were wasted (retried, thrown away, re-read), CPU per GiB; requests in flight against the fitted ceiling; the share of the time the slowest 1 % take, and its main stage |
| connections | the busiest connections as lanes over time (app), and how much of their time they carried a request |
| operator | what each layer did: attempts and operations rescued by the retry layer, time queued for a permit, requests cut by a timeout or the tail cut, bytes served from the cache |

One run shows what happened at its own load. A curve from it is a hint of where a limit is; only
`prove` measures the effect of a change.

### Request signals

Besides its stage timings a request row can carry what the response and the connection said.
The waterfalls of the slowest operations (terminal and app) list them per request, and
`show --by stage` summarises them per API:

| Signal | What it says |
|---|---|
| error code, Retry-After | the provider's own error (`SlowDown`, `ServerBusy`) and how long it asked to wait |
| tail-cut, body incomplete | a request cancelled early by `TailCutLayer` hedging, or a response body dropped before EOF |
| h2 streams | HTTP/2 streams active on the connection during the request |
| upload acked, send buffered | when the kernel saw the last request byte acknowledged, and when the body reached the send buffer: the end of the upload |
| cache, edge, age | CDN cache status (`hit`, `miss`), edge PoP and object age |
| region, class, sse | the bucket's region (`x-amz-bucket-region`), storage class and server-side encryption |
| rtt, min rtt, retransmits, Server-Timing | the connection's round trip, minimum RTT and retransmitted segments, plus the server's own timing header |

The compact profile shows the error code, Retry-After, tail-cut/incomplete body status and cache
status; `--detail` shows every signal.

`--since 3s --until 8s` shows one time range of the window (a burst, the seconds a rate limit
bit): its numbers, where the time went, the verbs, the requests by API and its slowest
operations, recomputed from the trace rows. When the rows were sampled it says so, and each row
counts for the operations it stands for. In the app, drag across the timeline or the heatmap; the
[evidence table](app.md#the-evidence-table) then lists every row of the range.

### Where the time goes

Each operation's wall time is split exactly; an instant counts once even when requests overlap:

| Stage | Time when … | If it dominates |
|---|---|---|
| queue | requests wait for a connection or an in-flight permit | a concurrency limit or a small pool; see `cold_connections` and `throttling` |
| connect | DNS, TCP, proxy and TLS of a new connection | connections are not reused, or the proxy or TLS is slow (`http.keep_alive`, `http.version`) |
| send | the request body goes out | upload bandwidth; `write.chunk`, `write.concurrent`. Uploads that share one saturated uplink are a `bandwidth_cap` (`layers.throttle.bandwidth`), not hung requests |
| TTFB | waiting for the first byte (the server's work plus one round trip) | the store or the distance to it; stragglers show as a long tail (`layers.tail_cut`). A TTFB that grows with the requests in flight, in a run that varied them at least twofold, is the service's queue: `throttling` without a 429/503 (below) |
| body | the response body arrives | download bandwidth per stream × streams; `read.chunk`, `read.concurrent`. Downloads that share one capped link are a `bandwidth_cap`, not hung requests; a body that stalls (far slower than the other bodies) is a hung request |
| stall | the body waits for your code to read it (client time: its own segment in a waterfall, never part of body) | the consumer, not storage |
| retry | the retry layer sleeps before the next attempt | throttling or errors; see the findings (`errors` on retried 5xx or lost connections: `layers.retry.min_delay`) |
| client | everything else: OpenDAL, signing, checksums | CPU (`client_bound`), tiny objects |

### How it is measured

- **Requests** are observed inside OpenDAL's own HTTP client (reqwest with rustls, exactly as
  OpenDAL builds it): a timed resolver, a connector layer that times each dial, the TLS
  ClientHello timestamp (which splits TCP from TLS), the response's connection identity (cold or
  warm), and the body timed as it arrives and as your code consumes it. Waiting inside reqwest's
  pool for an idle connection is part of TTFB. Kernel TCP statistics (RTT, retransmits) are read
  at the end of a request on Linux and macOS.
- **Operations** are the workload's logical calls (`read`, `write`, `stat`, `list`, a parquet
  scan); every request is attributed to the operation that caused it, including requests in
  OpenDAL's background tasks.
- **Open loop** (`--rate`): latency counts from the intended start, and arrivals that never
  started count in every percentile as censored values, so a slow server cannot hide behind fewer
  requests. A censored value is a lower bound (the arrival had waited that long when the window
  ended; nothing says how much longer it would have taken), so those percentiles are "at least"
  values. When more than 1 % of the scheduled arrivals never completed, the p99 has no upper
  bound at all (its rank falls among the censored arrivals): the open loop **stalled**. No limit
  is needed to judge that. The headline leads with it ("1808 of 3000 scheduled arrivals never
  completed (60.3%): the p99 is at least 1.80s and has no upper bound"), the profile's `checks`
  line and `verdict.problems` carry the same sentence, and the verdict is Critical. The
  bound is the run's own p99. The finding beside it says who fell behind: the service, when it
  queues (`throttling`), or the client (`client_bound`).
- **The checks** hold every run, closed or open loop, to fixed limits: no corrupted data, at
  most 1 % of operations failed, at least one operation completed. A problem is in the `checks`
  line and `verdict.problems`, and makes the verdict Critical. It is never an exit code: oprobe
  is not a CI gate, and has no SLA to configure.
- **A service that queues** (`throttling` with no 429/503) is read from timing alone, so it is
  held to more than a rejection is. The time to first byte is fitted against the requests in
  flight with one service time per storage API (a HEAD is quicker than a ranged GET at any
  load); the run must have varied its requests in flight at least twofold; the wait the model
  puts at the busiest level must be more than twice the client's own scheduling lag (`self`),
  which also grows with the requests in flight; and a run whose client was saturated has no
  such finding. Its remedy is advice: a cap on the requests in flight
  (`layers.concurrent_limit.http`) moves the wait from the service's queue to the client's. It
  shortens no operation and adds no throughput, so there is nothing for `prove` to measure, and
  `prove` refuses it. A run at a steady load shows no queue: its headline says the load was
  not varied. Vary it with `--set shape=ramp:FROM..TO/D` (arrivals per second, over `D`).
- **An open loop that fell behind** with CPU to spare kept every worker busy, so a steady one
  shows a single level of requests in flight: nothing in it tells a service at its capacity
  from too few workers, and `client_bound` says exactly that ("this run cannot tell") instead
  of advising more workers. A run that varied its load can tell: when the time to first byte
  grew with the requests in flight, the service queues (`throttling`, as above, and no
  `client_bound`); when it stayed put from half the requests in flight to all of them, the
  service had room and the workers are the bound (`client_bound`: raise `-c`).
- **Percentiles** are exact when every operation was kept, otherwise from histograms with three
  significant digits (within 0.1 %); the timeline's per-interval percentiles are from histograms
  with two (within 1 %). Counts always agree with the totals. The report keeps the run's whole
  latency distribution (`latency_histogram`, 20 bins per decade), and the latency distribution
  (in the app a tail plot: the share of operations slower than each latency, on log axes) is
  drawn from it whenever the trace rows are sampled.
- **The timeline** has one row per interval (1 s for the first ten minutes, then 10 s).
  Operations, goodput (`goodput_ops_per_s`: successes only; `ops_per_s` counts every attempt)
  and the latency quantiles belong to the interval an operation *started* in; requests
  (`requests_count`, retries included), throttled responses (`throttled_count`), retries and
  failures (`errors_count`) to the interval they *happened* in, so a 503 at +7 s is drawn at
  +7 s. `ops_count` says how many operations stand behind an interval's quantiles: a p99 needs
  about 1 000. Each interval also carries the same counters per verb (`verbs`).
- **The profiler's cost** is measured: `cargo bench -p oprobe-trace --bench overhead` compares
  the same operations with and without the layer (budget 2 µs per operation), and the profile's
  `self` section reports scheduling lag and CPU during the run. The client counts as
  saturated (`self.client_saturated`) when its CPU is at 90 % of the cores in use, or when its
  scheduling lag p99 passes a tenth of the run's median request and 5 ms: a lag moves each
  request's timestamps, so it matters next to the requests, not as a fixed number. A busy CPU
  leads with `client_bound` rather than a server limit. A lag with the CPU idle is a caveat
  under the other findings (it leads only alone): something beside the run held the client's
  threads, so rerun on a quieter machine before reading the timing. Beside a saturated client,
  counts (failures, throttled responses, pages, reused connections) stand, and a finding that
  reads timing stands when its delay dwarfs the lag.

## JSON

A finding's evidence values in the JSON can hold more than the profile prints:
`tail_stragglers` carries `replayed_p99_ms`, the p99 its operations would have had with the
remedy, replayed from their own request rows. It is an estimate of the remedy's size, which a
profile never prints (only `prove` sizes a change and measures it), so the brief, `show` and the
app leave it out.

`-o json` prints one document on stdout. `run` and `show` print the report
(`"schema": "oprobe.report/11"`), `prove` the prove result (`"schema": "oprobe.prove/11"`),
`show --list` the run list. Numeric fields carry their unit in the name (`_ms`, `_bytes`,
`_ratio`, `_count`), enums are `snake_case`, and fields are only ever added within 9.x. Errors are
`{"type":"error","error":{"code","message","hint","retryable","docs"}}`.

## Files

A stored run lives in `<data dir>/oprobe/runs/` as one `.oprobe` file (format `oprobe.run/11`: a
zstd stream of the header with the operator spec and workload, columnar segments of operation and
request rows, the per-second timeline, and the report). `oprobe-trace` writes `oprobe.trace/11`
files (one JSON document: the aggregates, service posture and sampled rows). `oprobe show FILE`
and the app open both, as well as standalone `.prove.json` (`oprobe.prove/11`) files.

A run file keeps every row up to `max_requests` rows (`[defaults]`, 1 000 000). Past that the
rows are thinned, each kept row carrying the operations it stands for; failed and throttled
operations are kept in full for twice as long, then thinned the same way. However long the run
and whatever it met, the file stays within what `show` and the app read (4 GiB of rows): a run
that reaches that keeps its aggregates exact and stops keeping rows.
