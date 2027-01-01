<p align="center"><img src="packaging/desktop/oprobe.svg" width="112" alt="oprobe"></p>

# oprobe

> **oprobe is a profiler for OpenDAL operators.**
> It shows what your `Operator` really does on the wire, names the layer that fixes it, and proves
> the fix before you ship it.

A program has `perf` and flame graphs. An [Apache OpenDAL](https://opendal.apache.org/) operator
has oprobe. It traces every backend request under every operation, stage by stage (queue, connect,
send, time to first byte, body, retry backoff), explains what it finds as **one OpenDAL change**,
and proves that change with an interleaved A/B test on the objective you care about.

[中文](README.zh-CN.md) · [Getting started](docs/getting-started.md) · [Concepts](docs/concepts.md) ·
[op.toml](docs/operator.md) · [CLI](docs/cli.md) · [Reading the profile](docs/reading-the-profile.md) ·
[Embedding](docs/embedding.md) · [App](docs/app.md) · [Install](docs/install.md) ·
[Accuracy](docs/accuracy.md) · [Troubleshooting](docs/troubleshooting.md)

## The loop: Profile → Explain → Prove

1. **Profile.** Drive a workload through an operator (`oprobe run s3://bucket/prefix`), or open a
   `.oprobe` file that [`oprobe-trace`](docs/embedding.md) wrote in production.
2. **Explain.** Each finding names a cause, shows the requests that are its evidence, and names the
   one OpenDAL remedy. It gives no numbers: a single run varies no load and cannot size a change.
3. **Prove.** `oprobe prove` runs the current operator and the one with the remedy interleaved
   (A B A B …), sizes the remedy where it has a size, and decides on the finding's objective (p99
   for throttling, goodput otherwise; or yours). When the change is better, the result is a
   **proven layer diff** you can copy; otherwise it says the change is not proven.
   Without a finding named it does so for every remedy in turn, keeps what helps, and proves the
   final operator against the original one. `oprobe run … --prove` does all three in one command, and in a terminal a run with a provable
   finding asks "prove it now? [Y/n]".

## Start in 60 seconds

```bash
# install (macOS / Linux; Windows, packages and cargo: docs/install.md)
curl -fsSL https://github.com/hxddh/oprobe/releases/latest/download/install.sh | sh

oprobe demo                      # profile a misbehaving S3 lab on your laptop: no account needed
oprobe prove last                # try every remedy, prove the whole operator (a minute or two)
oprobe run lab://throttle --prove   # or profile and prove in one command
oprobe                           # the app: runs, profile, operator, compare
```

`oprobe demo` is `oprobe run lab://demo`: a local S3 that makes every 40th request a straggler
that waits 250 ms (and throttles above 40 requests in flight). The brief names at most three findings,
each with its remedy as an `op.toml` path, and the next command:

```text
[Attention] 2.6% of GetObject, 2.4% of PutObject and 2.3% of HeadObject requests wait far longer for
  the server's first byte than their peers (stragglers).
  lab://demo · small-files · 8.0 s · run 20261130-102347-bb72
  ▲ 1 tail_stragglers (high confidence)
      123 GetObject stragglers wait ~261ms for the first byte against ~9.57ms for a typical
      GetObject; 59 PutObject stragglers wait ~261ms for the first byte against ~9.52ms for a
      typical PutObject; 18 HeadObject stragglers wait ~260ms for the first byte against ~9.52ms for
      a typical HeadObject; operation p50 9.71ms · p99 261ms
      remedy: layers.tail_cut + layers.retry.min_delay — re-issue requests far slower than their
        peers, after a short retry backoff (TailCutLayer + RetryLayer::with_min_delay)
      note: each cut request is sent again: more requests per operation, and more bytes when the cut
        one had started its body
      next: oprobe prove 20261130-102347-bb72 tail_stragglers
  1001.7 ops/s · 56.4 MiB/s · p50 9.71ms · p99 261ms · errors 0.00%
  full profile: oprobe show 20261130-102347-bb72 --detail · terms: https://github.com/hxddh/oprobe/blob/v18.5.0/docs/concepts.md#glossary
```

`prove last` tries each remedy: trials of the current operator (A) and of the changed one (B),
interleaved. It ends with one sentence, what it kept or dropped and why, and one diff (this run took
20 s; `--detail` adds the statistics):

```text
Set `layers.tail_cut = on`, `layers.tail_cut.percentile = 90`, `layers.retry.min_delay = 20ms`: goodput 990 ops/s → 1357 ops/s, p99 -68.5 %, high confidence.
  ✓ kept      tail_stragglers: layers.tail_cut=on layers.tail_cut.percentile=90 layers.retry.min_delay=20ms
             goodput 990 → 1357 ops/s, p99 -68.5 %; server −5.15ms, retry +0.51ms per operation
proven in step 1: 1 change tried, 1 kept
+ TailCutLayer::builder().percentile(90).safety_factor(1.5).min_samples(32).min_deadline(Duration::from_millis(50)).max_deadline(Duration::from_secs(10)).build()
~ RetryLayer::new().with_min_delay(Duration::from_millis(20))
op.toml:
[layers]
retry = { min_delay = "20ms" }
tail_cut = { percentile = 90 }
```

Then point it at your own storage:

```bash
oprobe run s3://my-bucket/oprobe --set options.region=eu-west-1
oprobe run op.toml --preset range-reads           # your operator, a parquet-like workload
oprobe run s3://a/x r2://b/x fs:///nvme/x         # several operators, one workload: a race
```

Writes go under a fresh `oprobe-run-<id>/` prefix and are cleaned up; `--dry-run` prints the plan and checks access (list, write and delete a 1-byte probe),
`--read-only` refuses every write, and `--max-requests/--max-bytes/--max-duration` are hard budgets
(for `prove`, `--max-duration` is the wall-time budget of the whole proof).

## Your operator: `op.toml`

The unit of everything is the OpenDAL `Operator`: a service, a layer stack, and read/write options.
oprobe reads it from a URL or from a file, `op.toml` (the recommended way to describe yours).

```toml
url = "s3://bucket/prefix"
[options]                       # OpenDAL service options
region = "eu-west-1"
[layers]                        # each key is one OpenDAL layer; absent = not in the stack
concurrent_limit = { http = 24 }
retry = { max_times = 3, jitter = true }
timeout = { op = "30s", io = "10s" }
[read]
chunk = "8MiB"
concurrent = 4
[http]
version = "auto"                # auto | h1 | h2
```

`--set layers.retry.max_times=5` or `--set read.gap=1MiB` changes one value. The diff between two
operators renders as Rust and as TOML. [The reference →](docs/operator.md)

## Findings and their remedy

| Finding | Cause | Remedy (`op.toml` path) |
|---|---|---|
| `throttling` | 429/503 above an in-flight level | `layers.concurrent_limit.http`, plus `layers.retry.jitter` |
| `throttling` | a service that queues beyond what it serves at once, with no 429/503 | a cap on the requests in flight, as advice: it moves the wait, there is nothing to prove |
| `rate_limit` | a request-rate ceiling | `layers.concurrent_limit.http` |
| `key_limit` | a hot prefix or key | the key layout (advice, not a layer) |
| `bandwidth_cap` | a bytes-per-second ceiling | `layers.throttle.bandwidth` on a capped uplink (writes); on a capped downlink not a layer |
| `tail_stragglers` | a few very slow server responses | `layers.tail_cut` |
| `hung_requests` | requests that never finish | `layers.timeout.io`, plus a short `layers.retry.min_delay` |
| `small_ranges` | many small range reads, or a large read streamed through one request | `read.gap` / `read.concurrent` |
| `slow_multipart` | multipart uploads that crawl, or a large write in one PUT | `write.concurrent`; for one PUT `write.chunk` with `write.concurrent` |
| `repeated_reads` | the same bytes read again and again | `layers.cache` (`CacheLayer`) |
| `serial_reads` | reads of one unit of work sent one after another | the application's code, when they do not depend on each other (not a layer) |
| `metadata_cost` | listings in small pages, a stat before every read | `list.limit`; skipping the stat is the application's (not a layer) |
| `cold_connections` | handshakes on the critical path, HTTP version | `http.keep_alive` / `http.version` (a service that closes connections: not a layer) |
| `client_bound` | your process is the bottleneck | none in storage; reported as such |
| `errors` | 5xx or lost connections that retries recovered | `layers.retry.min_delay`, plus `layers.retry.jitter` |
| `errors` | writes larger than `layers.throttle.burst`, refused by `ThrottleLayer` | raise `layers.throttle.burst` |
| `errors` | requests cut by the operator's own timeout | `layers.timeout.io` (or `layers.timeout.op`) |
| `errors` | transient failures no retry recovered | `layers.retry`, or `layers.retry.max_times` |
| `errors` | other failures that reached the application | none: fix their cause (`show RUN --by api`) |
| `invalid_run` | nothing completed, more than 1 % of the operations failed, or the window was shorter than the warmup | none: fix the run (credentials, endpoint, a longer `-d`); performance findings are withheld |

`run` names the remedy; only `prove` puts a number on it.

## Profile production: `oprobe-trace`

Add one layer to your own operator and save a profile the workbench opens like any other run:

```toml
[dependencies]
oprobe-trace = { git = "https://github.com/hxddh/oprobe", tag = "v18.5.0" }   # not on crates.io yet
```

```rust
let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());
let op = op.layer(layer);
handle.save("prod.oprobe")?;          // later: oprobe show prod.oprobe
```

With `Config::record_workload(MAX_OPS)` the file also records what your application asked for, so
the whole loop runs on your own workload: `oprobe run s3://test-bucket/x --replay prod.oprobe`
issues it again on generated objects and says whether it behaved as production did, and
`oprobe prove last` proves the remedy on it. After you deploy it, save another trace:
`oprobe show prod.oprobe after.oprobe` says whether production got better, did not change, got
worse, or cannot be compared.

Wrap what somebody waits for in `oprobe_trace::label("scan", future)`, and the profile, the comparison
and the proof go by that unit of work, not by single requests: how long a scan takes, what it waits for, and
which of its reads were sent one after another. [Units of work →](docs/embedding.md#labels)

`oprobe-trace` is an OpenDAL layer plus an instrumented `HttpFetch` (OpenDAL's own reqwest client,
observed). Memory stays bounded, the overhead is benchmarked (budget ≤ 2 µs per operation), and an
`Exporter` hook (with OpenTelemetry metrics behind the `otel` feature) sees every request.
[Embedding →](docs/embedding.md)

## The app

![Profile of the demo: the verdict, the proof, the finding and where the time went](docs/images/app-profile.png)

Run `oprobe` with no arguments: a native window when there is a display, the same app in your
terminal otherwise (also over SSH). On Linux the native window comes with the
`oprobe-desktop` build (it needs GTK 4); `install.sh` installs the terminal app. A sidebar lists your **runs**; the selection
opens in **Profile** (verdict, where the time went, the request waterfall of the slowest operations,
timeline, heatmap), **Operator** (your layer
stack beside each remedy: toggle a layer, press *Prove*, watch the trials stream in, copy the
diff) or, for several runs, **Compare**. It speaks 简体中文 and English. [More →](docs/app.md)

## For scripts and agents

Every command prints one JSON document with `-o json` (stdout carries only the result; progress
goes to stderr), errors carry stable codes and exit codes (0 ok · 1 runtime · 2 usage · 3 prove: worse
· 4 budget · 5 safety · 130 interrupted), and the JSON Schemas are in [`schemas/`](schemas).
Agents: [`skills/oprobe/SKILL.md`](skills/oprobe/SKILL.md) and [llms.txt](llms.txt).

The exit codes are a contract for scripts. oprobe is a profiler, not a CI gate: a profile of
shared storage varies from run to run, so gate on one with care. Two patterns:

```sh
# Stop when a profile is critical.
oprobe run s3://bucket/bench --existing data/ --max-requests 20000 -o json \
  | jq -e '.runs[0].brief.verdict.level != "critical"'
# Stop when a change makes the operator worse: prove exits 3.
oprobe prove last --with layers.retry.max_times=5 --max-duration 5m -o json > prove.json
```

## Install

| Platform | |
|---|---|
| macOS / Linux | `curl -fsSL https://github.com/hxddh/oprobe/releases/latest/download/install.sh \| sh` (`-s -- --cli` for the CLI without the app) |
| Windows | `irm https://github.com/hxddh/oprobe/releases/latest/download/install.ps1 \| iex` or the `.msi` |
| Debian / Ubuntu, Fedora / RHEL | `.deb` / `.rpm` from the release page |
| Rust (from source) | `cargo install --locked --git https://github.com/hxddh/oprobe --tag v18.5.0 oprobe` (`--no-default-features --features cli` for the CLI only, `--features gui` for native windows on Linux) |

The macOS and Windows packages are **not code-signed**: the first open needs one confirmation
([how](docs/install.md#first-open-of-unsigned-packages)). Every asset has a SHA-256 in `SHA256SUMS`
and a SLSA build provenance attestation; the install scripts check the SHA-256 and, when the GitHub
CLI is logged in, the attestation ([verifying](docs/install.md#verifying-a-download)).

oprobe sends no telemetry and talks only to the storage you point it at. [Privacy →](docs/privacy.md)

## License

Apache-2.0
