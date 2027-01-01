# Concepts

oprobe has six ideas: the **operator** you profile, the **workload** you drive through it, the
**profile** that comes out, the **findings** in it, each finding's **remedy**, and **prove**, which
turns a remedy into a number.

## Operator

An OpenDAL `Operator` is a service (S3, GCS, Azure Blob, a file system, …), a stack of layers
(retry, timeout, concurrency limit, …) and the options of its reads and writes. That is OpenDAL's
own model, and it is the unit of everything in oprobe.

oprobe reads an operator from:

- a URL: `s3://bucket/prefix`, `gcs://bucket`, `azblob://container`, `fs:///nvme/x`, `memory://`,
  or `lab://SCENARIO` for the built-in lab; the layers are OpenDAL's defaults plus `retry` and
  `timeout`;
- an operator file, `op.toml` (format `oprobe.operator/6`): the URL, service options, layers,
  read/write options and HTTP client settings ([reference](operator.md));
- a name, `[operators.NAME]` in the config file (an `op.toml` path is the recommended way;
  [the config file](operator.md#the-config-file)).

`--set PATH=VALUE` changes one value (`--set layers.retry.max_times=5`, `--set read.gap=1MiB`).
The difference between two operators is itself a value: it renders as Rust builder code and as
TOML, and it is what `prove` hands you.

Comparing two operators that differ in a layer is the same thing as comparing two that differ in
service. So `oprobe run s3://a/x r2://b/x fs:///nvme/x` races three backends with no extra
feature.

## Workload

A workload is an OpenDAL access pattern. Six presets cover the common ones:

| Preset | What it does | Default dataset |
|---|---|---|
| `small-files` (default) | whole-object reads (60 %) and writes (30 %), stats (10 %) | 256 × 64 KiB |
| `large-objects` | multipart writes (80 %) and full reads (20 %) | 2 × 32 MiB |
| `range-reads` | parquet-like: a stat, the footer, then vectored column-chunk ranges | 8 × 16 MiB |
| `list-stat` | lists (40 %) and stats (60 %) over a partitioned prefix | 512 × 4 KiB in 16 partitions |
| `lake` | a table in a lake: parquet scans with the footer by suffix range (60 %), manifest stats (25 %) and 16 KiB manifest reads (15 %) | 16 × 16 MiB in 4 partitions |
| `dataset` | a training scan: whole reads, every file once per epoch in a shuffled order (`--set access=shuffle` unless another is given) | 128 × 2 MiB |

Shape it with `-c/--concurrency`, `-d/--duration`, `--objects`, `--object-size`, `--rate`
(open loop: operations start on a schedule and latency counts from the intended start, so a slow
server cannot hide behind fewer requests), `--seed` and `--existing PREFIX` (read the objects
that are already there, write nothing).

oprobe writes its dataset under a fresh `oprobe-run-<id>/` prefix, warms up, measures, and
deletes the prefix. A run killed before it could clean up leaves its prefix behind; the next run
against the same target deletes it. The guard enforces budgets (`--max-requests`, `--max-bytes`,
`--max-duration`), `--read-only` and `--dry-run`.

**Budgets hold on the wire.** `--max-requests` and `--max-bytes` count every HTTP request the
command sends to the target and every body byte, as they are sent and received:

- in every phase before cleanup: the reachability check, the preflight, the dataset upload, the
  warm-up, the measurement and the verification of written objects;
- retries and re-sent requests included, each with its body;
- a request the budget has no room for is never sent, and a download stops at the chunk that
  crosses the byte budget, so a budget is overshot by at most the response chunks in flight,
  never by a whole operation;
- once a budget is spent, nothing more is sent: a request without a body is refused too, since
  its answer would only be cut. A body that does not fit in what is left of `--max-bytes` is
  refused and the error says so ("the next request (8.0 MiB) does not fit the byte budget: 1 B
  of 4.0 MiB used");
- cleanup is never counted and never refused: deleting the run prefix, deleting the preflight's
  probe object and aborting multipart uploads always run.

In-process services (`memory://`, `fs://`) send no HTTP request: their calls are counted as they
complete.

**A stopped run leaves no multipart upload.** When a budget, `--max-duration`, Ctrl-C (or
SIGTERM, SIGHUP), a closed terminal or Stop ends a run, the requests in flight are cut and the
operations they belong to end at once; they are neither completed nor failed operations, and are
not in the profile (an open-loop run counts them in neither its arrivals nor its achieved rate).
Every multipart upload a failed, timed-out or stopped write or dataset upload had started is
aborted (`AbortMultipartUpload`), so no part stays on the target to be billed where no object
listing shows it.

Stopping is bounded. An upload that was being created when the run stopped has 10 s to answer
(its answer carries the id it is aborted with), each abort 30 s, and the run waits at most 45 s
for all of them before it deletes its test data. An upload whose abort failed, whose creation
never answered or that was still in flight after that wait is named in the cleanup error: check
the target for it (`aws s3api list-multipart-uploads`, or a lifecycle rule that aborts
incomplete uploads).

A second signal ends the stop at once, and nothing can abort then. The run's marker records the
uploads still open, and the next run on that target names them, with the bucket lifecycle rule
that reclaims them (`AbortIncompleteMultipartUpload`); OpenDAL cannot list uploads in progress,
so oprobe cannot abort them later (9.7: the next run called the prefix clean).

**A closed stderr stops the run like a signal.** Progress goes to stderr. When its reader is
gone (the terminal or SSH session closed, `oprobe run … 2>&1 | head`), the first line that cannot
be written stops the command as Ctrl-C does: it cleans up, saves the partial run and exits 130.
With `-q` nothing is written while the run measures, so it runs to its end.

## Profile

A profile is what one operator did on one workload, saved as one `.oprobe` file:

- the operator spec and the workload, so the run can be reproduced exactly;
- every operation and every backend request under it, stage by stage: **queue** (waiting for a
  connection or a permit), **connect** (DNS, TCP, proxy, TLS on a fresh connection), **send**,
  **TTFB** (the server's time to the first byte), **body** (the transfer), **stall** (the body
  waiting for your code), and **retry backoff** between attempts;
- the aggregates: throughput and goodput, latency percentiles, per API and per stage, connection
  reuse, bytes and amplification, a per-second timeline and a latency heatmap;
- the findings.

Each operation's wall time splits exactly into queue + backend + retry + client, so "network,
server or my code?" has a measured answer. Long runs keep every aggregate exact and sample whole
operations (failed, throttled and slowest ones first: a run that fails for hours thins those
too), so memory and the run file stay bounded.

`.oprobe` files come from `oprobe run` and from [`oprobe-trace`](embedding.md) in production;
`oprobe show FILE` and the app open both. A production trace has the same shape: every OpenDAL
call your application makes is an operation with its requests, its keys hashed. What it lacks is
a workload oprobe chose, so nothing to replay: `prove` needs a run. [Reading the profile
→](reading-the-profile.md)

## Finding

A finding names a cause and shows its evidence. It is derived from the profile by fitting simple
limit models to the requests in flight over time (an in-flight ceiling where 429/503 start, or
where the service starts to queue requests without rejecting any; a request-rate ceiling; a
bandwidth plateau of the downloads or of the uploads; a hot key) and by reading the stage split (stragglers,
hung I/O, cold connections, small ranges, slow multipart, repeated reads, a busy client).

Every finding has a confidence: **high** only when the model explains most of the effect and
agrees across repeats. Throttling that made operations fail is reported as throttling, never as
an invalid run, and a handful of 429/503 that no limit model explains is still `throttling`, at
low confidence, never `errors`. The codes and their remedies are in the
[README](../README.md#findings-and-their-remedy); besides those, `errors` reports failures that
are not throttling and `invalid_run` a run whose numbers cannot be trusted (too short, nothing
measured). The remedy of `errors` follows what failed:

- transient failures the retries recovered (5xx, lost connections), a few operations that ran
  out of retries included: a shorter first retry backoff with jitter (`layers.retry.min_delay`);
- writes that OpenDAL's `ThrottleLayer` refused because they are larger than
  `layers.throttle.burst` (they fail as rate-limited with no 429/503 from the service): raise
  the burst to at least the largest write;
- requests the operator's own `TimeoutLayer` cut while the service was still answering (they
  fail as `timeout`): raise the shorter of `layers.timeout.io` and `layers.timeout.op`, which
  prove sizes upward from the one that fired (a run that failed more than 1 % of its operations
  is `invalid_run` first: correct the timeout and run again);
- transient failures that reached the application because no `RetryLayer` sent them again
  (`layers.retry`) or its attempts ran out (`layers.retry.max_times`, sized by prove): this finding
  leads, with `invalid_run` after it, and is proved on how many operations fail;
- anything else (credentials, permissions, the endpoint): not a layer.

## Remedy

Each finding names exactly **one** remedy, as an `op.toml` path: `layers.concurrent_limit.http`,
`layers.tail_cut`, `read.gap`, `http.keep_alive`, … A remedy that is not a layer (spreading keys
over prefixes for `key_limit`), or that no A/B test can measure (capping the requests in flight
in front of a service that queues without rejecting: the cap moves the wait, it shortens
nothing), is reported as advice, and `client_bound` has no storage remedy: their `next` says
where to look (`oprobe show RUN --detail`), and `prove` refuses them.

`run` gives the remedy and **no number**. A single run varies no load, so it cannot say how
large a limit should be or how much it would help; claiming so would be a guess.

## Prove

`oprobe prove RUN [FINDING]` is the only source of numbers (`oprobe run … --prove` runs it right
after the run). Without a finding it takes the steps below for every remedy in turn, keeps what is
`improved`, profiles the changed operator again after each kept change, and ends with a **total
proof** of the run's operator against the final one ([the whole operator](cli.md#the-whole-operator)).
Two metrics can each call the final operator better, so each is held to half the error: the chance
that a total proof claims a gain where there is none stays under 5 %. For one change:

1. **Choose the change**: the finding's remedy, or `--with PATH=VALUE`.
2. **Size it**: when the remedy has a size (a limit, a chunk), short trials over that one value
   find the knee of the objective, within `--max-throttle`. For a `rate_limit` finding the
   value must also stay under the rate the finding fitted: a cap whose own trial sends more
   requests per second than that is not chosen, even when its two seconds saw no throttle (a
   token bucket's burst hides the limit from a short trial).
3. **A/B test**: trials of A and B run in pairs. A trial's load starts before its window and goes
   on past it. What ends in the window is counted, whenever it began, so a remedy that queues or
   retries is not charged for the operations its window cut. The order is balanced: the pairs come in blocks
   of two, one `AB` and one `BA`, and which comes first in a block is drawn from the run's seed.
   A sequential test on the objective, against a noise floor learned from each side's
   consecutive trials (the A/A spread until B has its own), stops as soon as it can decide, or
   when the wall-time budget (`--max-duration`) would be exceeded. A trial that ends throttled
   is followed by a short cool-down, so the next trial (often the other side) does not start
   against a limit the last one drained.
4. **Decide**: `improved`, `trade_off`, `worse` (exit 3) or `inconclusive` on the objective: **goodput**
   (successful operations per second) or **p99**. By default it is the finding's: p99 for
   `throttling` and `rate_limit`, goodput for the others. The verdict is whether the
   objective's interval excludes no change, after the gates below:
   - The estimate is the mean of the paired log ratios (B over A, pair by pair), taken as the
     mean of the `AB` pairs' mean and the `BA` pairs' mean. An effect of the order itself (the
     second trial of a pair running warmer, or against a refilled limit) cancels in it.
   - The spread is the larger of the pairs' own spread and the A/A noise floor. The interval
     never goes below −100 %.
   - The interval is **sequential**: prove looks after every pair from the third on, so each
     look is held to a stricter level than one fixed-size test would be (the critical values
     are calibrated by simulation for the planned number of pairs, `--pairs`). Whenever the
     proof stops — a decision, the pair limit, the budget — the chance that it calls a change
     that is none stays under 5 %. An order effect widens the interval; it never moves it.
   - The proof also stops early when more pairs would not help (**futility**): the pairs so
     far rule out the smallest change the planned pairs could show at the noise measured. A
     note names that smallest change. A proof is never given up for a change it could have
     shown.
   - **After an early stop, read the interval, not the estimate.** A proof that stops early
     on a decision stopped because its estimate was large, so the estimate overstates the
     change on average. The interval does not: its coverage holds whenever the proof stops.
   - Shares (throttled requests, errors) are compared with Newcombe's interval. Secondary
     metrics are shown and never decide; each has a plain interval (not sequential) on its
     own trial-to-trial spread, not the objective's.
   - Deciding takes at least 3 pairs of trials; with fewer, the verdict is `inconclusive`.
   - **Two gates come before the objective.** A changed operator that throttles more than
     `--max-throttle` allows, or fails more operations than the run allows (1 %), and more
     than the current operator beyond chance, is `inconclusive` with a note: operations that
     fail fast lower a p99, and that is no improvement. A pair in which a trial has no
     objective at all (no successful operation, nothing measured) is not judged, and ends
     the proof.
   - **An improvement states its cost.** When the other performance metric (goodput for a
     p99 objective, the p99 for a goodput one) regresses beyond its own interval, the verdict
     is `trade_off`, with a note naming the cost ("goodput −21.7 % [−25.5 %, −17.8 %]").
   - **A p99 needs enough operations.** The p99 of a trial is one order statistic: its
     resolution is the spread of the latencies at the ranks 0.99·n ± 2·√(0.0099·n) of the
     trial's n operations, and the noise floor is never below it. When those latencies
     differ by more than 2× the p99 sits on a cliff (the edge of the throttled or retried
     operations, say), which side a trial lands on is chance, and a note says "p99 sits on a
     cliff: lengthen the trial" (`--trial`).
5. **Save**: every trial is saved as a run, a child of the prove, hidden from `show --list`.

The result is a **proven layer diff**: the objective's change with its interval, the evidence,
and the change as Rust and as TOML. Every result states where it was validated (the lab, MinIO,
your bucket).

## Before and after a deployment

`oprobe show BEFORE.oprobe AFTER.oprobe` compares two production traces of one application and
answers *improved*, *unchanged*, *worse* or *not comparable*. Nothing was randomized, so it is an
observation: whatever else changed between the two is in it. What it does about that:

- Operations are compared by kind (read, write, stat…, and size), at one mix common to both traces. More large
  reads than before are not a slowdown. Kinds in one trace alone are left out and named.
- When both traces hold [labelled](embedding.md#labels) units of work that cover 80 % of the storage time, units are
  compared, by label: a change that sends reads at once, or a limit that ends the refusals, can make every operation slower
  and the work faster. It takes 20 units in each trace, and 200 for their p99; with fewer it says so, and does not compare
  something else. When it compares operations although work is labelled, it says why.
- The interval comes from how much each trace varied within itself, over blocks of time.
- A verdict needs a change of p50 or p99 of 10 % or more whose interval excludes none, or a rise
  of the failure ratio by a point or more. *Unchanged* rules out a change of 20 % (p99: 30 %).
- *Not comparable* says why: other services, a client that stood still, too little time in
  operations of the same kind, a load that differs enough to explain the change, or traces that vary too much.

Traces of the same hours of two days, ten minutes or longer, tell the most.

## Glossary

The terms a profile and a proof print, in one line each.

| Term | Meaning |
|---|---|
| **operation** | one OpenDAL call (`read`, `write`, `stat`, `list`, …); it may send several requests |
| **unit of work** | one call of `oprobe_trace::label` in an application (a scan, a request it serves): what somebody waits for; it holds several operations |
| **request** | one HTTP request to the service; retries and range parts are requests of one operation |
| **throughput** | operations (or MiB) per second, failed ones included |
| **goodput** | *successful* operations per second: the work that got done; `prove`'s objective for most findings |
| **p50 / p99** | the latency half / 99 % of operations stay under; p99 is the slowest 1 % |
| **TTFB** | time to first byte: from the request sent to the first byte of the answer (the server's time, plus one network round trip) |
| **queue · connect · send · body · stall** | the stages of a request: waiting for a connection or a permit, opening one (DNS, TCP, TLS), sending, receiving the body, and the body waiting for your code |
| **retry backoff** | time an operation sleeps between attempts after a 429, 503 or another retryable failure |
| **throttled** | answered 429 (Too Many Requests) or 503 (Slow Down): the service refuses load; `throttled %` is the share of requests |
| **in flight** | requests sent and not yet answered at one moment; a limit "starts above N in flight" |
| **stragglers** | the few requests far slower than a typical one, usually waiting on the server (TTFB) |
| **amplification** | bytes or requests per operation above what the operation needed (over-read ranges, retries) |
| **cold connection** | a request that had to open a new connection instead of reusing one |
| **open loop** | operations start on a schedule (`--rate`), so a slow service cannot hide behind fewer requests |
| **confidence** | how well a finding's model explains the evidence: high, medium or low |
| **95 % interval** | the range `[low, high]` that holds the true change in 95 of 100 repeats of the proof, whenever the proof stopped (it is sequential, and adjusted for the order of the trials in a pair); a change whose interval includes 0 is not proven |
| **noise floor (`±`)** | how much two runs of the *same* operator differ (the A/A spread); a change smaller than it cannot be told from noise |
| **pair of trials** | one short run of A (the operator as it is) and one of B (with the change), back to back |
| **verdict** | `ok`, `review` (look before trusting the numbers), `attention` (a finding costs time) or `critical` (failures or a large cost) |

## Where oprobe stops

oprobe is not a load generator for benchmarking storage servers (use warp or elbencho), not a
monitoring system (use OpenDAL's metrics and OpenTelemetry layers, or `oprobe-trace`'s
exporter), not a CI regression gate and not a cloud bill estimator.
