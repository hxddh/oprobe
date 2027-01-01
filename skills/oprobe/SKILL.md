---
name: oprobe
description: Profile an Apache OpenDAL operator (S3, GCS, Azure Blob, R2, MinIO, OSS, COS, B2, fs) with the oprobe CLI - what it does on the wire, which OpenDAL layer fixes it, and an A/B test that proves the fix. Use when asked why an OpenDAL-based service reads or writes storage slowly, which layer or option to change (ConcurrentLimitLayer, RetryLayer, TimeoutLayer, TailCutLayer, ThrottleLayer, CacheLayer, read/write chunking, HTTP settings), or to open a .oprobe profile. Safe by default - plan first, run with budgets, never write without permission.
---

# oprobe

oprobe is a profiler for OpenDAL operators. Four commands: `run` (profile an operator on a
workload), `prove` (A/B-test a change and print the proven layer diff), `show` (a stored run or a
`.oprobe` file; `--list` for history) and `lab` (a local S3 with faults). `demo` is
`run lab://demo`. Every command prints one JSON document with `-o json`; schemas are in the
repository's `schemas/` (`run`, `plan`, `report`, `prove`, `prove-plan`, `show`, `run-list`,
`removed`, `lab`, `operator`, `error`, `events`; `show A B` prints a `run` document).

## Rules

1. **Never write to a real bucket without the user's explicit permission.** `run` writes test
   objects under `<prefix>/oprobe-run-<id>/` and deletes them. Without permission use
   `--existing PREFIX` (read-only, existing objects), `lab://SCENARIO` or `memory://`.
2. **Plan first**: `oprobe run OPERATOR --dry-run -o json` shows requests, bytes, objects written
   and deleted, and the ETA, and checks access (`plans[].access`: list, write + delete of a
   1-byte probe; a refused check exits non-zero with `access.error`). Tell the user before
   anything non-trivial.
3. **Always set budgets** on real storage: `--max-requests`, `--max-bytes`, `--max-duration`
   (exit 4, `safety.budget_exceeded`; the partial run is saved). For `prove`, `--max-duration`
   is the wall-time budget of the whole proof. Without one, a first run on a target gets only
   a time budget (twice the plan's ETA).
4. **Parse JSON, not text**: `-o json`. Branch on exit codes and `error.code`, never on prose.
   A run prints `runs[].brief`: `verdict`, `numbers`, `findings[]` with `remedy.path` and
   `next.argv` (run it as is), and for a replay `replay`. `--detail` adds the full `report`.
5. Never pass credentials in arguments: they come from the environment (`AWS_*`,
   `GOOGLE_APPLICATION_CREDENTIALS`, `AZURE_STORAGE_*`) or from `[options]` in an operator file
   that references `${ENV_VARS}`.
6. `run` names a remedy but **no number**. Only `prove` measures a change; never present a run's
   remedy as a guaranteed improvement.
7. `oprobe prove RUN` tries every remedy and proves the final operator as a whole. For a change of
   your own, change one thing at a time: `--set PATH=VALUE` on `run`, `--with PATH=VALUE` on `prove`.

## Workflow

```sh
oprobe demo -o json                                   # no credentials: what a profile looks like
oprobe run s3://bucket/prefix --existing data/ -c 16 -d 15s \
  --max-requests 20000 --max-duration 1m --dry-run -o json  # plan
oprobe run s3://bucket/prefix --existing data/ -c 16 -d 15s \
  --max-requests 20000 --max-duration 1m -o json            # profile (saves the run)
oprobe show last --by stage -o json                   # where the time went, per stage
oprobe show last --since 3s --until 8s -o json        # one time range (`range`), from the rows
oprobe prove last --max-duration 5m -o json   # every remedy in turn, then the whole operator
oprobe prove last throttling --objective p99 --max-duration 5m -o json   # one: runs[].brief.findings[].next.argv
oprobe prove last --with layers.tail_cut=on --objective p99 -o json   # a change of your own
oprobe run lab://throttle --prove -o json              # run, then prove its remedy: `prove` beside `runs`
oprobe show --list -o json                            # history (prove trials hidden)
oprobe show prod.oprobe -o json                       # a profile written by oprobe-trace
oprobe show prod.oprobe --by label -o json            # storage time per `oprobe_trace::label`
oprobe show before.oprobe after.oprobe -o json        # did production get better: `comparison.change`
oprobe run s3://test-bucket/x --replay prod.oprobe -o json   # the workload it recorded, on generated objects
```

`OPERATOR` is a URL (`s3://bucket/prefix`, `gcs://…`, `azblob://…`, `fs:///path`, `memory://`,
`lab://demo`), an operator file (`op.toml`: `url`, `[options]`, `[layers]`, `[read]`, `[write]`,
`[http]`) or a name from the config file's `[operators.NAME]`. Several operators in one `run`
race on the same workload. Workload: `--preset small-files|large-objects|range-reads|list-stat|lake|dataset`,
`-c`, `-d`, `--objects`, `--object-size`, `--rate`, `--seed`, `--existing PREFIX`.

`RUN` is a run id, an id prefix, `last`, `last~N` or a run's `.oprobe` file.

## Reading results

- `show` (and `run --detail`, as `runs[].report`) prints `report` (`oprobe.report/11`): `verdict.level` (`ok`, `review`, `attention`,
  `critical`) and `verdict.headline`; `findings[]` with `code`, `severity`, `cause`, `evidence`
  (numbers, operation ids, time windows) and `remedy`: `remedy.path` (the `op.toml` path it
  changes; absent when it is not a layer), `remedy.with` (paths changed with it), `remedy.text`
  and `remedy.next` (the command to run next, usually the `prove` that tests it). A command of a
  production trace says `OPERATOR`: put a **test bucket** there, never the traced one.
- Finding codes and their remedy: `throttling` → `layers.concurrent_limit.http` (+
  `layers.retry.jitter`; advice only, with no `prove`, when the service queues without a
  429/503), `rate_limit` → `layers.concurrent_limit.http`, `key_limit` → key layout
  (advice), `bandwidth_cap` → `layers.throttle.bandwidth` (writes; on reads not a layer),
  `tail_stragglers` → `layers.tail_cut`,
  `hung_requests` → `layers.timeout.io` (with a short `layers.retry.min_delay`), `small_ranges` → `read.gap` / `read.concurrent`,
  `slow_multipart` → `write.chunk` / `write.concurrent`, `repeated_reads` → `layers.cache`,
  `metadata_cost` → `list.limit` (a stat before each read: the application's, not a layer),
  `serial_reads` → the application's code (reads of a labelled unit of work that waited for one
  another; they *may* be able to run at once: check in the code whether a read needs the one before it),
  `cold_connections` → `http.keep_alive` / `http.version`, `client_bound` → none (the client is
  the bottleneck); also `errors` (→ `layers.retry.min_delay` + `layers.retry.jitter` when retries
  recovered the failures, `layers.retry` or `layers.retry.max_times` when they did not, a longer `layers.timeout.io` / `.op`
  when the operator's own timeout cut requests the service was still answering, raise `layers.throttle.burst` when ThrottleLayer refused writes larger
  than it, else none) and `invalid_run`. Failures that a retry would end lead before `invalid_run`, and `prove` judges them on
  how many operations fail (`objective: failures`).
- `prove` (`oprobe.prove/11`): `verdict` (`improved`, `trade_off`, `worse`, `inconclusive`), `objective`,
  `objective_delta` (estimate with interval), `pairs_count`, `secondary[]` (each with its
  `interval`; shown, never decisive), `lead` (the result in one sentence), `settings` (the change typed:
  `[{path, value}]`) `steps` (each change tried,
  its `outcome` and `why`), `stages` (time per stage before and after) and `diff` with every kept
  change as `rust` (the changed lines), `toml`, and `operator_rust`: the whole operator with its
  imports, Rust that compiles as written. Every result's `next[]`
  gives each step as `cli` and as `argv`. Hand the user the diff only when
  `verdict` is `improved`: otherwise the change is not proven (the text says so, and the JSON
  keeps the diff for reference). `--objective` defaults to the finding's own (p99 for
  `throttling` and `rate_limit`, goodput otherwise).

Exit codes: 0 ok · 1 runtime · 2 usage · 3 prove: the change is worse on the objective · 4 budget ·
5 safety refusal · 130 interrupted. Errors: `{"type":"error","error":{"code","message","hint",
"retryable","docs"}}` (`detail`, when present, is the storage library's own report).

The exit code is a contract for scripts. oprobe is a profiler, not a CI gate: a profile on
shared storage varies from run to run, so gate on it only with care. Two patterns:

```sh
# Stop when the profile is critical.
oprobe run s3://bucket/bench --existing data/ --max-requests 20000 -o json \
  | jq -e '.runs[0].brief.verdict.level != "critical"'
# Stop when the change is worse: prove exits 3 (inconclusive and improved exit 0).
oprobe prove last --with layers.retry.max_times=5 --max-duration 5m -o json > prove.json
```

## Profiling production

To profile a service's real traffic, add the `oprobe-trace` layer to its operator
(`let (layer, handle) = oprobe_trace::layer(oprobe_trace::Config::default());`), save with
`handle.save("prod.oprobe")`, then `oprobe show prod.oprobe -o json`.
Wrap each unit of work somebody waits for in `oprobe_trace::label("scan", future)`: `units[]` then has its
duration, round trips and share of time with the storage, and comparisons and proofs go by it.
`Config::declare("layers.retry.max_times", 5)`, one call per setting (or, for an operator built with `Operator::from_uri`, `Config::declare_uri(uri)` and `oprobe_trace::register(config)` in place of `layer`), says how the operator is built, so a replay
starts from it. `Config::record_workload(MAX_OPS)` also records what the application asked for: `oprobe run
OPERATOR --replay prod.oprobe` issues it again on generated objects (give it a bucket for tests,
not the production one), its `runs[].brief.replay.matched` (`report.replay` in `show`) says whether it did the recorded work (`replay.differs`: in another time, so that
its numbers and a proof's are the test environment's: say so), and
`oprobe prove last` proves a remedy on it. Once the saved change is verified and deployed, save a
new trace and run `oprobe show prod.oprobe AFTER.oprobe -o json`: `comparison.change.verdict` is
`improved`, `unchanged`, `worse` or `not_comparable` (with `reasons`). Report it as observed, never
as proven; on `unchanged` or `worse` advise a rollback, or a new replay and prove.
`runs[].verified.held` = `unclear` means the run could not tell: run it again.
