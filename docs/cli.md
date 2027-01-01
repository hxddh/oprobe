# CLI reference

oprobe has four commands and an alias. Without a command it opens [the app](app.md).

```text
oprobe                     # the app (a native window, or the terminal without a display)
oprobe run   OPERATOR…     # profile; several operators = side by side
oprobe demo                # = oprobe run lab://demo
oprobe prove RUN [FINDING] # A/B test → the verdict, and the layer diff once proven
oprobe show  [RUN|FILE]…   # the profile (several = side by side); --list for history
oprobe lab   [SCENARIO]    # a local S3 with faults
```

`oprobe COMMAND --help` prints the same flags as this page; a test keeps the two in sync.

## Global flags

| Flag | Meaning |
|---|---|
| `-o, --output text\|json` | the result on stdout as text (default) or one JSON document (env `OPROBE_OUTPUT`); logs and progress always go to stderr. Every JSON result ends with `next` (each step a `title`, the `cli` line quoted for a POSIX shell, and the same command as `argv` to run without one) and `warnings` |
| `--color auto\|always\|never` | colors (default: `[defaults] color` in the config file, else `auto`; `NO_COLOR` is honoured) |
| `-q, --quiet` | no progress or informational messages on stderr |
| `--non-interactive` | never prompt or redraw (implied when stdin or stdout is not a terminal) |
| `--config PATH` | (hidden from `--help`) the config file (default: `OPROBE_CONFIG`, else `<config dir>/oprobe/config.toml`) |
| `-h, --help` | help (`-h` for a summary) |
| `-V, --version` | the version |

## `oprobe run OPERATOR…`

Profile one or more operators on the same workload. Several operators run one after another on
the same workload and form one comparison. Prints the brief: the verdict, at most three findings
with their remedy, and the next command. The run is saved; `-o json` prints the runs, each
with its `brief`, and the comparison when there are several (`schemas/run.json`). The brief holds
the target, the verdict, the key numbers and every finding: its cause, its remedy's operator path
(`remedy.path`, `remedy.with`; prove sizes the value) and its next step (`next.cli`,
`next.argv`). `--detail` adds each run's full `report` (`schemas/report.json`, as `show -o json`).

`OPERATOR` is a URL (`s3://bucket/prefix`, `lab://demo`, `fs:///tmp/x`, `memory://`) or an
operator file ([`op.toml`](operator.md), the recommended way to describe your operator). A name
from the config file's `[operators.NAME]` also works. A URL's path is the root, percent-decoded
(`s3://bucket/my%20data` is the prefix `my data`); a `?root=` beside a path is refused.

**The loop in one command**

| Flag | Meaning |
|---|---|
| `--detail` | the whole profile instead of the brief, as `show RUN --detail` (`-o json`: each run's full `report` beside its brief) |
| `--prove` | after the run, prove the whole operator with the defaults of [`prove`](#oprobe-prove-run-finding), and print the proof and the diff; one operator only (exit 2 for several). The exit code is the proof's. With nothing to prove, a warning says so and the run stands alone. `-o json` prints one document: the run set with the proof as its `prove` |

In a terminal, a plain `run` whose run has a provable finding asks "prove it now? [Y/n]" after
the brief (not with `--non-interactive`, `-q` or `-o json`).

**The loop's end.** A run of an operator that a stored prove proved (`improved` or `trade_off`),
on the workload of the prove's baseline run, is checked against the proof: "verified: matches the
proof" (inside the proven interval) or "better than the proof", and no further prove is
suggested: a finding whose remedy the proven change makes says `applied in this run (…): what is
left is the service's`, with no `next`. "Short of the proof by N points" means more than one run
varies by (the spread of the prove's own pairs, at least its noise floor, on top of the proven interval's own width). Less than that, or a run whose client itself
stood still, is "not verified yet: … run it again", which changes nothing about the case. When it
was the baseline run whose client stood still, the prove's own baseline trials are the baseline. The
operator's warm-up is not part of the comparison when one of its layers forces a longer one
(`layers.tail_cut` warms up 2 s). `-o json`: the run's `verified`
(`prove_id`, `baseline_run_id`, `baseline_trials_count` when they replace that run, `objective`, `expected`, `observed_ratio`, `held`: `within`,
`beyond`, `short` or `unclear`, with `short_by_ratio` and `unclear_because`); `show` of that run carries the same `verified`.

**Workload** ([concepts](concepts.md#workload))

| Flag | Meaning |
|---|---|
| `--preset NAME` | `small-files` (default), `large-objects`, `range-reads`, `list-stat`, `lake` (parquet scans, manifest stats and reads), `dataset` (each file read once per epoch, shuffled) |
| `-c, --concurrency N` | concurrent operations |
| `-d, --duration DURATION` | the measurement window (`30s`, `2m`) |
| `--objects N` | dataset objects to generate |
| `--object-size SIZE` | size of each generated object (`16MiB`) |
| `--rate OPS` | open-loop arrival rate (operations per second, 0.001 to 1 000 000); latency counts from the intended start |
| `--existing PREFIX` | profile the objects already under `PREFIX`; writes nothing (implies `--read-only`) |
| `--replay FILE` | replay the workload a trace file recorded ([recording one](embedding.md#recording-the-workload)): its operations at their times, with its object sizes and ranges, on objects generated under the run prefix. `-d` replays the first part of it (default: all of it, at most 60 s); `-c` caps the operations in flight (default: twice the recording's peak). `--preset`, `--objects`, `--object-size`, `--rate` and `--existing` do not go with it |
| `--seed N` | seed of the workload's random choices |
| `--set PATH=VALUE` | change one value of the operator or the workload, repeatable (`--set layers.retry.max_times=5`, `--set read.gap=1MiB`, `--set layers.cache=off`; [paths](operator.md#--set)). A workload setting with a flag (`-c`, `-d`, `--objects`, `--object-size`, `--rate`, `--seed`, `--preset`, `--existing`) is given by its flag only |

**Safety**

| Flag | Meaning |
|---|---|
| `--dry-run` | print the plan (requests, bytes, objects written and deleted, ETA, budgets; a warning when it would spend one) and check access with the requests a run opens with: list one key, then write and delete a 1-byte probe under the run prefix (no write with `--read-only`). Nothing is stored. A target that refuses the check exits with the error the run would fail with (`plans[].access.error`; `-o json`: `schemas/plan.json`) |
| `--read-only` | refuse every write and delete (exit 5) |
| `--max-requests N` | send at most this many HTTP requests to the target (calls, for `fs://` and `memory://`), retries and the dataset upload included; the next one is not sent (exit 4) |
| `--max-bytes SIZE` | transfer at most this many body bytes, up and down, e.g. `10GiB`; a request body that does not fit is not sent, a download is cut where it crosses the budget, and a dataset larger than the budget is refused before it is uploaded (exit 4) |
| `--max-duration DURATION` | stop after this much wall time, e.g. `5m` (exit 4). The first run on real storage (not `lab://`, `memory://` or `fs://`; no run of that target stored) with no budget given, by flag or `[defaults.budgets]`, gets one: twice the plan's ETA, at least the ETA plus a minute, with a warning. Requests and bytes stay uncapped: a closed loop's count grows with the service's speed |

**A replay is compared with its recording** (the `replay:` line; `runs[].brief.replay` and the report's `replay` in the JSON): operations, requests, p50 and
p99, over the same part of the log. It is as recorded when each is within 10 % (a quantile: beyond what
its number of operations can tell apart, with 1 ms of slack), at least 100 operations ran, and at most 1 % of the
recorded ones were left out (renames, and reads of more than 1 024 ranges, are not replayed; a listing
sends as many pages as it did, of the replay's own objects; an object that was not there is asked for,
and is not there). With 10 [labelled](embedding.md#labels) units of work or more that hold 80 % of the operations' time, p50, p99 and the mean are the units' (a p99 only as far as that many show one), and inside a unit each operation follows the one it followed
when recorded. Units the application started one after another are replayed so (`units_follow`), for up to twice the time they took. A URL starts from the layers and options the application [declared](embedding.md#say-how-your-operator-is-built), under `--set`. A replay that did other work (operations or requests) says why, and `prove` refuses it (exit 2). One that did the
recorded work in another time says so (`replay.differs`): the service is farther or nearer than production's, or a fault of
production is missing. It can be proved on, and the proof says that its numbers are this environment's. Its objects, of more than 10 GiB in all, are
only generated when `--max-bytes` allows them. Run it on a bucket for tests, in the region of the
recorded one, from a machine as near: a replay writes objects and sends the recorded load again.

A budget too small for the run is refused before anything is sent (exit 4), with the size it
needs: a duration budget shorter than the warmup and a second of the window, a dataset upload
that alone would spend the request budget, or a dataset larger than the byte budget.

A budget that stops a run cuts what is in flight, aborts the multipart uploads it interrupted,
saves the partial run and cleans up. Budgets cover the whole command: every operator of the
run, and every phase but cleanup (see [concepts](concepts.md)). When a later operator cannot run
(a spent budget, a target that fails), the runs before it are printed, then its error. `[defaults.budgets]` in the
config file sets defaults. Ctrl-C, SIGTERM and SIGHUP stop a run the same way (exit 130).

```bash
oprobe run s3://bucket/oprobe
oprobe run lab://throttle --prove
oprobe run op.toml --preset range-reads -c 16 -d 1m
oprobe run s3://a/x 'r2://b/x?account_id=ACCOUNT_ID' --set layers.concurrent_limit.http=32
oprobe run prod --existing data/2026/ --max-requests 50000
oprobe run s3://test-bucket/x --replay prod.oprobe
```

## `oprobe demo`

`oprobe run lab://demo`, with the same workload and safety flags as `run`. Every 40th request
of the lab is a straggler that waits 250 ms, and it throttles above 40 requests in flight. Its default
workload is small files (64 × 64 KiB) with 16 workers for 8 s; `oprobe prove last` then
proves the whole operator in about a minute.

## `oprobe prove RUN [FINDING]`

Prove a change of a run's operator with an A/B test. Without `FINDING` or `--with` it proves
[the whole operator](#the-whole-operator); with one of them, that change alone. When a remedy has
a size, short trials pick it first. Then the current
operator and the changed one run interleaved until a sequential test decides on the objective, or
the budget ends. One sentence leads, in plain words: the change, the objective from A to B, the
other metric and how sure ("Set `layers.concurrent_limit.http = 8`: p99 ≥ 252ms → 64.0ms, goodput
unchanged, high confidence."), or why the operator stays as it is. `--detail` adds the statistics
after it: the verdict with its 95 % interval, the pairs and the noise, the sizing, every metric's
change as a forest row (`├──●──┤` over its interval, `┊` no change, `░` the noise), the time of
each stage before and after with its interval, and every note (`oprobe show PROVE_ID` prints them too). Then, when the change is proven
(`improved`, `trade_off`), the layer diff ([Rust](operator.md#the-diff), with the imports, the
layer order and the Cargo features it needs, and TOML; with `--detail` the whole operator as Rust,
`diff.operator_rust` in the JSON) and `next:`, the changed operator on
the run's workload (as `next[0]` in the JSON), with, for an `improved` change not saved, `save:`
`oprobe prove PROVE_ID --save op.toml`, which writes the change without running the proof again; otherwise `change not proven: …`, no code to paste (the
JSON keeps the diff), and `next:` when another proof is worth running (longer trials, or the
run's next finding). For agents, the JSON carries the lead as `lead` and the
change typed as `settings` (`[{"path": "layers.concurrent_limit.http", "value": 8}]`: numbers
and booleans as such), beside `diff`. `-o json` prints the prove result (`schemas/prove.json`). Exit 3 when the change
is worse on the objective.

### The whole operator

`oprobe prove RUN` tries every remedy the run's findings name, main cause first:

1. Each remedy is sized and A/B-tested on top of the changes kept so far, on its own objective.
   One that is `improved` is kept; every other verdict drops it. The cap of a limit
   (`throttling`, `rate_limit`) is kept as a `trade_off` too, so that what follows is measured
   without refusals; the total proof then says what the whole costs.
2. After a change is kept, the changed operator is profiled again: removing one bottleneck can show
   another, and a remedy that no longer applies is not tried. A change that was dropped is tried
   once more after another one was kept.
3. The **total proof**: the run's operator against the final one, in new interleaved pairs. The
   final operator is better only when goodput or p99 is better and the other is no worse; a gain
   that costs the other metric is a `trade_off`, for you to decide. When the only kept change was
   proven on the run's own operator with no other step after it, that proof is the total proof.

```text
Set `layers.retry.jitter = on`, `layers.concurrent_limit.http = 24`: p99 ≥ 1.30s → ≥ 139ms, goodput unchanged, high confidence.
  ✓ kept      throttling: layers.retry.jitter=on layers.concurrent_limit.http=24
             p99 ≥ 1.30s → ≥ 138ms, goodput unchanged; queue +63.1ms per operation
  ✗ dropped   small_ranges: read.concurrent=2
             goodput 380 → 385 ops/s: within the noise; queue +17.4ms per operation
total proof: the run's operator against the one with the 1 kept change, in 3 new pairs
```

Each step says what it changed, why it was kept or dropped and which stage's time moved. One diff
holds all kept changes. The first line prints how long it may take; `--max-duration`,
`--max-requests` and `--max-bytes` are budgets of the whole walk. Stopped by a budget (exit 4) or
Ctrl-C, it reports what was proven until then and says that the final operator was not proven as a
whole. In the JSON, `steps` lists every step with its own trials and verdict, and `stages` the time
of each stage before and after. `--save` writes the final operator when it is `improved`.

### Trials

The proof is made of **trials**: short runs of the current operator (A) and the changed one (B),
plus the sizing trials. It starts by printing how many trials it may take and the ETA of the
whole proof; `--dry-run` prints the same estimate (and the plan of one trial) and sends nothing.

A verdict other than `inconclusive` needs at least **3 pairs** of trials (one A and one B). The
orders are balanced in blocks of two pairs, one `AB` and one `BA`, and which comes first in a
block is drawn from the run's seed (`notes` says so). When the
budget allows fewer, the verdict is `inconclusive` (exit 0) with a note. When no pair ran at all,
the text says `not measured` and prints no diff; `-o json` still prints a valid result
(`verdict: "inconclusive"`, `pairs_count: 0`, a note). When the changed operator's trials
throttle more than `--max-throttle` allows, and more than the current operator's by more than
that allowance (beyond chance), the verdict is `inconclusive` too, with a note: the service's
limit, not the change, set what was measured. Throttling the change did not cause passes: a
service that answers 503 whatever the operator does (`lab://noisy`) throttles both alike.

Sizing follows the same bound. A remedy for throttling (`throttling`, `rate_limit`) is sized
among the values whose trials stay within `--max-throttle`; any other remedy among the values
that add no more than `--max-throttle` to what the run already had. When no value qualifies,
the least throttled one is tested and a note says so ("no value met --max-throttle"); the rule
above still decides the verdict. A trial is over `--max-throttle` only beyond chance (as the
rule above judges): a few throttled answers in a 1 s trial do not refuse its value.

The same holds for failures, on either objective: a changed operator whose operations fail more
than the run allows (1 %), and more than the current operator's, is `inconclusive` with a note
(a timeout that fails the slow operations lowers the p99 and improves nothing). A pair in which
a trial has no objective to compare (no successful operation, or nothing measured) is not
judged: the proof stops there and a note says so.

An improvement that costs the other performance metric is a `trade_off` (exit 0), with a note
naming the cost: on a p99 objective, goodput fell beyond its own interval; on a goodput
objective, the p99 rose beyond its. The diff is shown, as for `improved`; `--save` writes only an
`improved` one. Requests per operation and bytes moved stay informational: they are what a
remedy pays by design. When the objective decides while the other metric still leans worse by
more than 3 % but its interval includes no change, the proof runs on (up to `--pairs`) until it
can tell, and a note says so.

When the proof stops early because more pairs would not help, a note names the smallest change
its planned pairs could have shown at the noise it measured. An `inconclusive` proof that ran
all its pairs ends in a takeaway: the trial length that would decide it if the change is as
large as its estimate (`--trial`, within the run's own window), which `next` runs; or, when no
such trial fits, that this workload has too little data to decide it. On `--objective p99`, when the
latencies around a trial's p99 differ by more than 2×, a note says `p99 sits on a cliff: lengthen
the trial`: pass a longer `--trial`, so that each trial has enough operations to place its p99.

`prove` refuses a run that cannot be judged on performance (`invalid_run`: it failed, or it is partial
and too short); profile the operator again first. One kind is proved: a run whose operations fail for
want of a retry (`errors`, with the remedy `layers.retry` or `layers.retry.max_times`) is judged on how many of them fail
(`failures`), since the latency and goodput of such a run describe failures. That an operation then takes longer, because it
waits for its retry, is shown and is no trade-off.

A proven change says what it costs, on a line of its own (`cost: …`): retries that outlast a much shorter outage than before
(their backoffs added up), one and a half times the requests per operation or more, and, for a replay, what the
application's own OpenDAL does not have of it.

The verdict is whether the objective's interval excludes no change. The interval is on the
paired log ratios of the objective (B over A, pair by pair):

- Its estimate is the mean of the `AB` pairs' mean and the `BA` pairs' mean, so an effect of the
  order itself (the second trial of a pair running better or worse) cancels.
- Its spread is no smaller than the noise floor: the spread a pair's ratio would have from the
  trial-to-trial spread of A and of B alone, each learned from that side's consecutive trials
  (until B has two trials, it is assumed as noisy as A: the A/A spread; a floor learned from a
  single A/A difference is doubled).
- It is sequential: `prove` looks after every pair from the third on, and the interval of each
  look is as wide as the plan of `--pairs` looks requires, so that the verdict is wrong about a
  change that is none in fewer than 5 % of proofs, whenever the proof stops. A plan of more
  pairs therefore needs clearer evidence at its early looks. `pairs_max_count` in the result is
  that plan.

Shares, such as throttled requests, are compared with Newcombe's interval; each other secondary
metric gets the objective's own sequential test on its pairs (`secondary[].interval`), so its
row reads like the objective's. They are shown and never decisive. Besides the other latency metric, the throttled share and the error share,
they show what the change costs: `requests_per_op` (a tail cut or a hedge sends more) and
`backend_bytes_per_logical_byte` (a cache that fetches whole objects for small ranges moves
more). After an early stop the estimate overstates the change on average (the
proof stopped because it was large); the interval's coverage holds.

The ETA printed first is learned from the run being proved: what it took around its warm-up and
window, how long its last operations kept retrying after the window, and a cool-down per
throttled trial. The first pair corrects it when it was off. Under `--max-duration` the line
says how many trials the budget is estimated to fit; the proof runs every trial that really
fits.

A trial that ends throttled (429/503) is followed by a cool-down before the next trial starts:
the longest `Retry-After` it saw, at least twice the trial warm-up (250 ms to 2 s), at most 5 s.
The cool-down counts in the budget, Ctrl-C interrupts it, and `notes` says how often it
happened.

`--max-duration` is the one wall-time budget of the whole proof: no trial starts that would not
end within it, and no cool-down is waited past it (a pair whose second trial no longer fits
after the first one's cool-down is left incomplete and out of the result). When a budget (`--max-duration`, `--max-requests`, `--max-bytes`) stops the prove
part-way, it still prints and saves the partial result (`budget_exceeded: true`, usually
`inconclusive`) and exits 4; its trials stay attached, so `oprobe show --rm PROVE` removes them.

`RUN` is a run id, an id prefix, `last`, `last~N` or a run's `.oprobe` file. `prove` refuses a production trace, and prints the `oprobe run` command to prove on instead:
`--replay` of the trace when it [recorded its workload](embedding.md#recording-the-workload),
else a similar workload. OPERATOR in it is yours to name: a bucket for tests of the same service, never the one recorded. A replay does the work that was recorded and no more, so goodput says nothing of it: a proof on one is judged on the time a unit of work takes on average
(`unit_mean`) when the trace has 10 of them or more, and on p99 when it has not or `--objective p99` asks for it. Its trials
are as long as it takes to tell that average (up to 200 units each), each A/B pair replays the next part of the log, and
when the recording is too short to decide, the takeaway says how long a one would. `FINDING` is a finding code (`throttling`, `tail_stragglers`, …); a finding whose
remedy is not a layer (`key_limit`, `client_bound`, a bandwidth cap on reads) has nothing to prove,
and `prove` refuses it with where to look instead. Without `--objective`, a finding is proved on
its own objective, the one its `next` command names: failures where a retry is missing, `p99` for `throttling` and `rate_limit` (a
cap takes the
throttled operations' backoffs out of the tail; it cannot raise goodput while spare workers keep
the service at its limit). The objective's change prints with its 95 % interval
([glossary](concepts.md#glossary)).

| Flag | Meaning |
|---|---|
| `--with PATH=VALUE` | prove this change alone, repeatable |
| `--objective goodput\|p99` | what the change is judged on: successful operations (or bytes) per second, or the worst per-operation p99 latency. Default: the finding's objective (`p99` for `throttling` and `rate_limit`), else goodput |
| `--max-throttle RATIO` | share of throttled requests a change may cause, e.g. `0.1%` or `0.001` |
| `--trial DURATION` | measurement window of one trial (default `1s`, lengthened to hold four operations at the run's median latency, with a note; at most the run's own window) |
| `--pairs N` | A/B pairs at most, 3 to 12 (default 12); a value outside that range is a usage error (exit 2) |
| `--max-duration DURATION` | wall-time budget of the whole proof, e.g. `5m` |
| `--save FILE\|OPERATOR` | when the verdict is `improved`, write the proven change to an `op.toml` file or to `[operators.OPERATOR]` in the config file. A new file gets the operator with its `${ENV}` references and without secret values; the run's own `op.toml` (or another of the same service) is patched in place; the config file's path saves to the run's `[operators.NAME]`. Any other existing file is refused before a trial runs. The proof is saved first: a save that fails is a note. With a prove id (or `last-prove`) as RUN, the change of that stored proof is saved and no trial runs; one that is not `improved` is refused |
| `--detail` | after the lead sentence, the statistics: the verdict's interval, the pairs and the noise, the sizing, the secondary metrics, every note, and a change of layers as options of `Operator::from_uri` (`diff.options` in the JSON). "high confidence" in the lead means the whole interval is at least half the estimate; "moderate" that it is beyond chance only |
| `--dry-run` | print the number of trials and the ETA of the whole proof, and exit (`-o json`: `schemas/prove-plan.json`) |
| `--read-only` | refuse every write and delete (exit 5) |
| `--max-requests N`, `--max-bytes SIZE` | send at most this many HTTP requests or body bytes, over every trial (exit 4) |

Every trial is saved as a run, a child of the prove, and hidden from `show --list`. A prove
stopped before its result is saved (Ctrl-C) deletes its trials.

```bash
oprobe prove last                                 # the whole operator
oprobe prove last --save op.toml
oprobe prove last-prove --save op.toml            # save what is proven already
oprobe prove last throttling                      # one remedy alone
oprobe prove last throttling --save op.toml
oprobe prove last --with layers.tail_cut=on --objective p99
oprobe prove 20261122-0915 small_ranges --max-duration 10m
```

## `oprobe show [RUN|FILE]…`

Print a profile: a stored run, or a file (`.oprobe` from `run` or from
[`oprobe-trace`](embedding.md), or a report `.json`). Without an argument, the last run.
Pass two or more runs or files to compare them side by side on goodput, bandwidth, latency,
retries, throttling and stage split (`-o json`: the `run` document, `schemas/run.json`, `--detail` adds the per-API
comparison table and each run's full `report`). The differences say what a stored prove of one of the runs expected of
another that runs its proven operator, and what that run observed (`prove … expected goodput
+30.5 % [+18.1, +44.2]; this run observed +27.0 %`): `prove --save op.toml` ends with the command
that runs the file on the run's workload, then `show RUN last`. A trace and its reproduction: which
of the trace's findings the run reproduced.
**Two traces** answer whether production got better from the earlier to the later one
(`comparison.change`): `improved`, `unchanged`, `worse` or `not_comparable`, with the change of
p50 and p99 (of the units of work when both traces [label](embedding.md#labels) them) and their intervals ([how](concepts.md#before-and-after-a-deployment)). It is an
observation, not a proof. When a proved run replayed the earlier trace, the answer is kept on
that run's case. The order of the runs does not matter. `-o json` for one run prints the shown run (`schemas/show.json`: the report of `schemas/report.json`, where it is stored, and the `by` and `range` sections when asked for); `--list -o json` the run list
(`schemas/run-list.json`; `-n` limits the runs and the proves alike), and `--rm -o json` the deleted ids, a prove's trial runs after it (`schemas/removed.json`). A prove id, unambiguous prove prefix, `last-prove`, or `.prove.json` file (`show --list`
lists them) prints that prove's stored result as `prove` printed it (`schemas/prove.json`), also
after its run was removed.

A trace from `oprobe-trace` is recognised by its content, whatever its name. Its report has
`run.source = "trace"` and shows `production trace` where a run shows its workload. Its
operations are the application's OpenDAL calls (keys hashed), and the findings a trace supports
are derived: errors, throttling, hung requests, stragglers, cold connections, small ranges, slow
multipart, repeated reads and, in [labelled](embedding.md#labels) work, reads that wait for one another (not bandwidth cap or client bound). `prove` refuses a trace
(exit 2): it needs a run oprobe drove, such as `run --replay` of that trace, which is the first
step in its `next`.

| Flag | Meaning |
|---|---|
| `--list` | list the stored runs (prove trials hidden) and the proves; a long change is cut in the list (`show PROVE` prints it whole) |
| `--all` | with `--list`: include the prove trials |
| `-n`, `--limit N` | with `--list`: at most N runs and N proves, newest first (default 20) |
| `--rm RUN…` | delete stored runs (a run named twice is deleted once) |
| `--detail` | every section of the profile: the timeline (one row per interval of 1 s, or 10 s after ten minutes; long runs merge rows), the spread of the requests over keys, sizes, prefixes and remotes, the operator and the five slowest operations |
| `--by stage\|api\|conn\|label` | group the requests by stage, storage API, connection, or the label the application gave its work ([`oprobe_trace::label`](embedding.md#labels); refused when nothing carries one); by stage, a last `retry backoff` row is the operations' waits between attempts, and the shares are of the requests' time and those waits together |
| `--since DURATION` | only the time range from this far into the window: its goodput, latency quantiles, failures, requests, retries and throttling, where the time went, the verbs, the requests by API and the slowest operations, recomputed from the trace rows (`-o json`: the `range` object). With `--by`, only the range's requests are grouped. In an open-loop run (`--rate`), the arrivals due in the range that never started are counted (`missed_arrivals_count`) and count in its percentiles, each at the least it waited, as in the whole run: the percentiles are then "at least" values, printed with `≥` (`latency_at_least`) |
| `--until DURATION` | only the time range up to this far into the window (default: its end) |

An operation counts in the range it started in, a request in the range it was sent in. When the
run kept only a share of its rows, the range says so: its counts are estimates and its quantiles
weighted by the operations each row stands for.

```bash
oprobe show --list
oprobe show last --since 3s --until 8s
oprobe show last --by stage
oprobe show prod.oprobe --detail
oprobe show prod.oprobe --by label
oprobe show before.oprobe after.oprobe
oprobe show --rm last~3 last~4
```

## `oprobe lab [SCENARIO]`

Serve a local S3-compatible lab with faults until Ctrl-C and print its endpoint (`-o json`:
`schemas/lab.json`). Point any S3 client at it, or use `lab://SCENARIO` as an operator to start one
inside a run.

Without a scenario, the lab has no faults (`clean`). Each scenario has a default workload, used by
`run lab://SCENARIO` when no flag says otherwise, and that workload shows the fault: a run finds
the finding in the last column (a test runs each one). The app offers the first six.

| Scenario | Faults | Default workload | Finding |
|---|---|---|---|
| `demo` | 8 ms latency, 2.5 % stragglers (+250 ms), 503 SlowDown above 40 concurrent requests | small-files, 64 × 64 KiB, 16 workers, 8 s | `tail_stragglers` |
| `throttle` | 5 ms latency, 503 SlowDown above 8 concurrent requests | small-files, 64 workers | `throttling` |
| `stragglers` | 5 ms latency, 3 % of requests wait 400 ms | the profile's | `tail_stragglers` |
| `bandwidth` | 5 to 50 ms latency, all response bodies share 16 MiB/s | reads of 32 × 512 KiB, 8 workers | `bandwidth_cap` |
| `flaky` | 5 ms latency, 4 % 500 InternalError, 2 % connection resets | the profile's | `errors` |
| `ratelimit` | 12 ms latency, 503 SlowDown above 100 requests/s (token bucket, burst 30) | reads of 64 × 16 KiB, 16 workers | `rate_limit` |
| `lossy` | 20 ms latency, responses capped at 4 MiB/s per stream | whole reads of 8 × 4 MiB, 4 workers, 2 s | `small_ranges` |
| `parquet` | 8 ms latency, 503 SlowDown above 24 concurrent requests | the parquet preset, 6 workers | `small_ranges` |
| `hotkey` | 5 ms latency, 503 SlowDown above 40 requests/s per key | zipf(1.2) reads of 64 × 16 KiB, 16 workers | `key_limit` |
| `queueing` | an M/M/4 queue, 10 ms mean service time | reads of 64 × 16 KiB, 16 workers | none: latency grows with load, no limit to find |
| `timevarying` | 5 ms latency, 503 SlowDown above 600 requests/s, 150 requests/s from 1.5 s into the measured window | reads of 64 × 16 KiB, 16 workers | `rate_limit` |
| `noisy` | 5 ms latency, 5 % random 5xx unrelated to the load | reads of 64 × 16 KiB, 8 workers | `errors` |
| `hang` | 20 ms latency, one GET in 50 stalls 2.5 s halfway through its body | reads of 64 × 64 KiB, 16 workers | `hung_requests` |
| `uplink` | 5 ms latency, every upload stream is read at 32 MiB/s | large-objects, 4 workers | `slow_multipart` |
| `dial` | 5 ms latency, every new connection waits 20 ms before its handshake | reads of 64 × 16 KiB, 4 workers, `http.keep_alive = false` | `cold_connections` |
| `churn` | as `dial`, and every connection closes after one response (HTTP/1.1 only) | reads of 64 × 16 KiB, 4 workers | `cold_connections` |
| `listing` | 5 ms latency, every list page 25 ms more | listings of 4 partitions of 128 keys, 4 workers, `list.limit = 16` | `metadata_cost` |

A default operator value (`dial`, `listing`) applies to the bare `lab://SCENARIO` URL only, and
`--set` overrides it.

| Flag | Meaning |
|---|---|
| `--bind ADDR` | the address to listen on (default `127.0.0.1:9000`) |
| `--allow-remote` | allow binding to a non-loopback address (`0.0.0.0`, LAN IP); refused without this flag because the lab accepts static lab credentials without authentication |
| `--max-store-size SIZE` | (hidden from `--help`) cap total in-memory object bytes stored by the lab (default `8GiB`; returns `507 InsufficientStorage` above it) |

## Run references

`last` (the newest run), `last~N` (N runs before it), a full id (`20261122-091512-ab12`), an
unambiguous id prefix, or a label (`--set label=NAME`; the newest run with it). `show` also takes
a path to a file.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | ok |
| 1 | runtime failure (auth, network, storage, internal) |
| 2 | usage or configuration error |
| 3 | `prove`: the change is worse on the objective |
| 4 | a budget stopped the command |
| 5 | a safety rail refused the command |
| 130 | interrupted (Ctrl-C, SIGTERM, SIGHUP) |

Errors carry a stable code (`-o json`: `{"type":"error","error":{"code":…}}`, schema
`schemas/error.json`); [troubleshooting](troubleshooting.md#error-codes) lists them.

## Environment

| Variable | Meaning |
|---|---|
| `OPROBE_OUTPUT` | default `-o` |
| `OPROBE_CONFIG` | the config file |
| `OPROBE_DATA_DIR` | where runs are stored (default `<data dir>/oprobe/`) |
| `NO_COLOR` | no colors |
| `HTTPS_PROXY`, `HTTP_PROXY`, `NO_PROXY` | the egress proxy, unless `http.proxy` is set |
