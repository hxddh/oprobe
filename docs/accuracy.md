# How often is a conclusion right?

A profiler that is sure and wrong costs more than one that says it cannot tell. So oprobe is
measured on workloads whose cause of slowness is known, because the measurement made it, and the
count that matters is the last column: findings at **high** confidence that the cause does not
produce. The test fails when more than 5 % of the high-confidence findings are wrong.

- **Right**: the cause's finding, at high or medium confidence.
- **Unsure**: the cause's finding at low confidence. The run says it cannot tell, and what would.
- **Missed**: no such finding.

## 12.0

Release build, Linux, 4 cores, five runs of 2 s for each lab case and of 10 s for each MinIO case.
**None of 109 high-confidence findings was wrong** (at 95 % confidence, fewer than 3 in 100 are, on
these cases). Of 165 runs with a known cause, 163 named it, 2 were unsure and none missed it.

### The lab, on a quiet client

| Case | Cause | Right | Unsure | Missed | Sure findings | Of them wrong |
|---|---|---|---|---|---|---|
| lab://clean -c 2 | none | – | – | – | 0 | 0 |
| lab://throttle | `throttling` | 4 | 1 | 0 | 0 | 0 |
| lab://ratelimit | `rate_limit` | 5 | 0 | 0 | 5 | 0 |
| lab://timevarying | `rate_limit` | 5 | 0 | 0 | 2 | 0 |
| lab://hotkey | `key_limit` | 5 | 0 | 0 | 1 | 0 |
| lab://bandwidth | `bandwidth_cap` | 5 | 0 | 0 | 0 | 0 |
| lab://stragglers | `tail_stragglers` | 5 | 0 | 0 | 5 | 0 |
| lab://hang | `hung_requests` | 5 | 0 | 0 | 5 | 0 |
| lab://flaky | `errors` | 5 | 0 | 0 | 5 | 0 |
| lab://noisy | `errors` | 5 | 0 | 0 | 5 | 0 |
| lab://uplink | `slow_multipart` | 5 | 0 | 0 | 0 | 0 |
| lab://dial | `cold_connections` | 5 | 0 | 0 | 5 | 0 |
| lab://churn | `cold_connections` | 5 | 0 | 0 | 5 | 0 |
| lab://parquet | `small_ranges` | 5 | 0 | 0 | 5 | 0 |
| lab://parquet -c 48 | `throttling` | 5 | 0 | 0 | 0 | 0 |
| lab://listing | `metadata_cost` | 5 | 0 | 0 | 5 | 0 |

### The lab, on a client whose CPUs are all busy

| Case | Cause | Right | Unsure | Missed | Sure findings | Of them wrong |
|---|---|---|---|---|---|---|
| lab://clean -c 2 | none | – | – | – | 0 | 0 |
| lab://throttle | `throttling` | 5 | 0 | 0 | 0 | 0 |
| lab://ratelimit | `rate_limit` | 5 | 0 | 0 | 4 | 0 |
| lab://timevarying | `rate_limit` | 5 | 0 | 0 | 4 | 0 |
| lab://hotkey | `key_limit` | 5 | 0 | 0 | 3 | 0 |
| lab://bandwidth | `bandwidth_cap` | 5 | 0 | 0 | 0 | 0 |
| lab://stragglers | `tail_stragglers` | 5 | 0 | 0 | 5 | 0 |
| lab://hang | `hung_requests` | 5 | 0 | 0 | 5 | 0 |
| lab://flaky | `errors` | 5 | 0 | 0 | 5 | 0 |
| lab://noisy | `errors` | 5 | 0 | 0 | 5 | 0 |
| lab://uplink | `slow_multipart` | 5 | 0 | 0 | 0 | 0 |
| lab://dial | `cold_connections` | 5 | 0 | 0 | 5 | 0 |
| lab://churn | `cold_connections` | 5 | 0 | 0 | 5 | 0 |
| lab://parquet | `small_ranges` | 5 | 0 | 0 | 5 | 0 |
| lab://parquet -c 48 | `throttling` | 4 | 1 | 0 | 0 | 0 |
| lab://listing | `metadata_cost` | 5 | 0 | 0 | 5 | 0 |

### The lab, on a client that is paused

The process is stopped for 60, 400 and 150 ms in turn, about a third of the time, as a laptop's sleep,
a debugger or a throttled container does. Debug build, three runs of 2 s for each case, not in the totals
above. None of 25 high-confidence findings was wrong; of 45 runs with a known cause, 35 named it, 7
were unsure and 3 missed it. What it costs is certainty: a limit that itself changes over
time (`lab://timevarying`) is not told from the pauses.

| Case | Cause | Right | Unsure | Missed | Sure findings | Of them wrong |
|---|---|---|---|---|---|---|
| lab://clean -c 2 | none | – | – | – | 0 | 0 |
| lab://throttle | `throttling` | 1 | 2 | 0 | 0 | 0 |
| lab://ratelimit | `rate_limit` | 3 | 0 | 0 | 3 | 0 |
| lab://timevarying | `rate_limit` | 0 | 0 | 3 | 0 | 0 |
| lab://hotkey | `key_limit` | 3 | 0 | 0 | 1 | 0 |
| lab://bandwidth | `bandwidth_cap` | 3 | 0 | 0 | 0 | 0 |
| lab://stragglers | `tail_stragglers` | 0 | 3 | 0 | 0 | 0 |
| lab://hang | `hung_requests` | 3 | 0 | 0 | 3 | 0 |
| lab://flaky | `errors` | 3 | 0 | 0 | 3 | 0 |
| lab://noisy | `errors` | 3 | 0 | 0 | 3 | 0 |
| lab://uplink | `slow_multipart` | 3 | 0 | 0 | 0 | 0 |
| lab://dial | `cold_connections` | 3 | 0 | 0 | 3 | 0 |
| lab://churn | `cold_connections` | 3 | 0 | 0 | 3 | 0 |
| lab://parquet | `small_ranges` | 3 | 0 | 0 | 3 | 0 |
| lab://parquet -c 48 | `throttling` | 1 | 2 | 0 | 0 | 0 |
| lab://listing | `metadata_cost` | 3 | 0 | 0 | 3 | 0 |

### The lab, under an engine's traffic

A query engine's requests, recorded and replayed: bursts of footers, then of column chunks of 40 KiB to 1.5 MiB, query after
query. Debug build of 18.0, one run of each case, not in the totals above. Until 17.0 such replays could be sure of a `bandwidth_cap` no
service had: bodies of 1 to 2 ms look slower the more run at once, because the client gets to them later.

| Case | Cause | Right | Unsure | Missed | Sure findings | Of them wrong |
|---|---|---|---|---|---|---|
| clean | none | – | – | – | 0 | 0 |
| throttle | `throttling` | 1 | 0 | 0 | 1 | 0 |
| bandwidth | `bandwidth_cap` | 1 | 0 | 0 | 1 | 0 |
| stragglers | `tail_stragglers` | 1 | 0 | 0 | 1 | 0 |
| flaky | `errors` | 1 | 0 | 0 | 1 | 0 |
| dial | none | – | – | – | 0 | 0 |

### MinIO, causes the client makes

| Case | Cause | Right | Unsure | Missed | Sure findings | Of them wrong |
|---|---|---|---|---|---|---|
| a small, plain load | none | – | – | – | 0 | 0 |
| keep-alive off | `cold_connections` | 5 | 0 | 0 | 5 | 0 |
| lists of 16 keys a page | `metadata_cost` | 5 | 0 | 0 | 5 | 0 |
| column chunks 2 MiB apart, one by one | `small_ranges` | 5 | 0 | 0 | 0 | 0 |

`lab://clean` runs with 2 workers: at the default 16, the lab and the client in one process take
about 83 % of these 4 cores, and on a slower machine the client is the bound.
`lab://lossy` and `lab://queueing` are not in the tables: the first has two true descriptions, and
the second's cause (a service that queues) has no finding of its own.

## What these numbers do not say

They come from oprobe's own lab and from MinIO on one machine. No cloud service was measured: S3,
GCS, Azure Blob, R2 and OSS have limits, tails and noise the lab only imitates. A cause a service
makes on its own (its throttling, its stragglers) is unknown to a measurement from outside, so on a
real service only causes the client makes are counted.

## Measure your own service

From a checkout, against a bucket for tests (it writes about 1 GiB under a run prefix, and deletes
it):

```sh
OPROBE_ACCURACY_TARGET='s3://test-bucket/accuracy?region=eu-west-1' OPROBE_ACCURACY_ROUNDS=5 \
  cargo test --release -p oprobe --test accuracy real_service_causes -- --nocapture --exact
```

The target is any [OPERATOR](operator.md): a URL, or an `op.toml` with `${ENV}` credentials. The
lab's tables: `lab_causes`, `lab_causes_on_a_busy_client`, `lab_causes_on_a_paused_client` and `lab_causes_in_an_engines_traffic` in place of `real_service_causes`,
without the target. Numbers from a real service are welcome in an issue.
