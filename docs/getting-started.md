# Getting started

Ten minutes from install to a proven change: profile the local lab, explain what it finds, prove
the fix, then do the same on your own storage. No account is needed until the last step.

## 1. Install

```bash
curl -fsSL https://github.com/hxddh/oprobe/releases/latest/download/install.sh | sh
# Windows, packages, from source: docs/install.md
```

## 2. Profile the lab

```bash
oprobe demo
```

`demo` is `oprobe run lab://demo`. The lab is an S3-compatible server inside oprobe on 127.0.0.1:
every 40th request is a straggler that waits 250 ms for its first byte, and it throttles
(503 SlowDown) above 40 requests in flight. The default workload writes, reads and stats small objects
with 16 workers for 8 seconds:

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
  full profile: oprobe show 20261130-102347-bb72 --detail · terms: https://github.com/hxddh/oprobe/blob/v9.12.0/docs/concepts.md#glossary
```

The brief that `run` prints has three parts:

- **the verdict**: its level (OK, Review, Attention, Critical) and the top finding's cause;
- **at most three findings**, costliest first, each with its cause, its evidence (counts and the
  requests themselves) and its remedy as an `op.toml` path, such as `layers.tail_cut`;
- **the next command**, `oprobe prove RUN FINDING`.

Here every API has stragglers: each holds a worker for a quarter of a second, so the slowest 2.5 %
of requests cost the run a third of its throughput.

The run is saved. `oprobe show last` prints the whole profile, `oprobe show last --by stage`
groups the requests by stage, and `oprobe show --list` lists the history.

## 3. Prove the remedy

```bash
oprobe prove last
```

`prove` takes the run's operator (A) and the same operator with the top finding's remedy (B);
`oprobe prove last FINDING` proves another finding's. For a remedy with a size, such as a
concurrency limit, it first runs short sizing trials over that one value and picks the knee of
the objective. Then it runs trials of A and B interleaved, pair by pair in a balanced order,
until a sequential test against the noise floor decides, or the budget (`--max-duration`) runs
out. It starts with the
number of trials and the ETA of the whole proof, and prints each trial as it ends (on stderr):

```text
prove tail_stragglers · goodput · run 20261205-030601-72eb · prove 20261205-030611-2e6c
6–24 trials (3–12 pairs of A and B) · ETA 22s – 54s
· B #1 : 1369.9 ops/s · p99 ≥ 82.0ms · 0.00 % throttled
· A #1 : 1044.9 ops/s · p99 ≥ 261ms · 0.00 % throttled
· A #2 : 1041.0 ops/s · p99 ≥ 261ms · 0.00 % throttled
· B #2 : 1379.0 ops/s · p99 ≥ 82.0ms · 0.00 % throttled
· A #3 : 1048.0 ops/s · p99 ≥ 261ms · 0.00 % throttled
· B #3 : 1388.0 ops/s · p99 ≥ 81.8ms · 0.00 % throttled
```

The verdict is `improved`, `trade_off` (improved at a cost a note names), `worse` (exit 3) or
`inconclusive`, on the finding's objective (p99
for `throttling` and `rate_limit`, goodput otherwise; `--objective` overrides it). Only an
`improved` result ends with the diff:

```text
improved on goodput: +31.8 %, 95 % interval [+15.3, +50.6] (3 pairs of trials, noise ±2.0 %) · lab://demo (local lab)
secondary (not decisive; 95 % intervals): p99 -68.6 % [-70.1, -67.0] · requests/op +1.8 % [-3.1, +7.0] · bytes moved/byte +0.8 % [-4.1, +5.9] · throttled 0.00 % → 0.00 % · errors 0.00 % → 0.00 %
note: TailCutLayer re-issues through RetryLayer: its first backoff is shortened so a cut request is retried at once; trials warm up 11.5 s because the layer ignores its first 10 s
+ TailCutLayer::builder().safety_factor(1.5).min_samples(32).min_deadline(Duration::from_millis(50)).max_deadline(Duration::from_secs(10)).build()
~ RetryLayer::new().with_min_delay(Duration::from_millis(20))
op.toml:
[layers]
retry = { min_delay = "20ms" }
tail_cut = true
```

The diff is Rust you can paste into your operator, and the same change as `op.toml`. TailCutLayer
ignores its first 10 seconds, so the first candidate trial warms it up for 11.5 s and the later
ones reuse it: this proof took 21 seconds. To prove a change of your own: `oprobe prove last --with layers.retry.jitter=on`.

## 4. Open the app

```bash
oprobe
```

The app shows the same runs in a sidebar. A run opens in Profile or Operator, and two or more selected runs open in Compare. In the Operator
view you can toggle a layer, press *Prove* and watch the trials arrive. See [the app](app.md).

## 5. Your storage

oprobe uses the credentials your OpenDAL code would use (`AWS_*`, `~/.aws` profiles,
`GOOGLE_APPLICATION_CREDENTIALS`, `AZURE_STORAGE_*`), or the options in `op.toml`.

```bash
oprobe run s3://my-bucket/oprobe --dry-run      # the plan: requests, bytes, objects, ETA
oprobe run s3://my-bucket/oprobe --set options.region=eu-west-1
```

Writes go under `s3://my-bucket/oprobe/oprobe-run-<id>/` and are deleted at the end. To touch
nothing, profile existing objects read-only: `--existing data/2026/`. Budgets stop a run hard:
`--max-requests 100000 --max-bytes 10GiB --max-duration 5m`.

Put your real operator in a file and profile it on the workload that looks like yours:

```bash
cat > op.toml <<'EOF'
url = "s3://my-bucket/oprobe"
[options]
region = "eu-west-1"
[layers]
retry = { max_times = 4, jitter = true }
[read]
chunk = "8MiB"
concurrent = 4
EOF
oprobe run op.toml --preset range-reads
```

The four presets are `small-files`, `large-objects`, `range-reads` and `list-stat`
([concepts](concepts.md#workload)). Several operators run one after another on the same workload
and form one comparison: `oprobe run op.toml 'r2://bucket/x?account_id=ACCOUNT_ID'` (R2 needs the Cloudflare account id, or an endpoint).

## 6. Production

To profile the traffic your service already sends, add the [`oprobe-trace`](embedding.md) layer
to its operator and open the `.oprobe` file it saves with `oprobe show FILE` or in the app.

Next: [concepts](concepts.md) · [op.toml](operator.md) · [reading the profile](reading-the-profile.md)
· [CLI](cli.md)
