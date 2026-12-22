# How often is a conclusion right?

A profiler that is sure and wrong costs more than one that says it cannot tell. So oprobe is
measured on workloads whose cause of slowness is known, because the measurement made it, and the
count that matters is the last column: findings at **high** confidence that the cause does not
produce. The test fails when more than 5 % of the high-confidence findings are wrong.

- **Right**: the cause's finding, at high or medium confidence.
- **Unsure**: the cause's finding at low confidence. The run says it cannot tell, and what would.
- **Missed**: no such finding.

The tables are filled in from the release build of 12.0.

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
lab's tables: `lab_causes` and `lab_causes_on_a_busy_client` in place of `real_service_causes`,
without the target. Numbers from a real service are welcome in an issue.
