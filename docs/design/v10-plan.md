# oprobe 10 — evaluation of the next major, and of what the dependencies now offer

Status: decided 2026-12-03 (§6). 9.12 is done (§7). The plan for 10 is now [`v10.md`](v10.md), which supersedes §5.

## 1. How this was evaluated

**Three read-only reviews**, each checked against the code at the lines given:
- **OpenDAL.**
  - What 0.59.5 offers that oprobe does not use.
  - What the unreleased 0.60 on OpenDAL's main branch changes.
  - Sources: the crate sources and OpenDAL's `upgrade.md` on main.
- **The other dependencies.** Each locked version was diffed against its latest release on crates.io.
- **The major.** The design docs, the schemas and the code were read for debt only a major can pay,
  and for product gaps no minor could close.

**The rule for a major (v6.md §1, §6):**
- Only a major may break the contract.
- It must still remove as much as it adds.
- It needs evidence from users.

## 2. The dependencies

### What 9.12 can take now (no break, no new surface)

| Dependency | Locked → latest | Decision |
|---|---|---|
| rustls | 0.23.46 → 0.23.47 | **Take.** A TLS 1.2 write past the cipher suite's limit was dropped silently; it is now an error. Both sides use rustls: the instrumented client and the lab. Lockfile only. |
| nsh (5 crates) | 0.7.2 → 0.8.0 | **Take.** One test signature changes: `Dialog` is now `AlertDialogRequest` (`tests/ui.rs:444`). See the first item below. |
| jsonschema (dev) | 0.63.2 → 0.64.1 | Take; trivial. |
| opentelemetry | 0.32 → 0.33.1 | **Hold.** `opendal-layer-otelmetrics` 0.59.5 still needs 0.32, and 9.4 already had to revert this move. Nothing in 0.33 is needed. It moves with OpenDAL 0.60. |
| foyer, tokio, hyper, hyper-util, reqwest, clap, schemars | already latest | Nothing to use without new knobs. |

**What nsh 0.8 offers that oprobe should use:**
- **System quit requests on Windows and Linux** (`set_quit_request_options`), where 0.7 handled them
  on macOS only.
  - Today a logout or shutdown during a run or a prove skips the app's "Stop and Quit"
    (`store.rs:1590`), and with it the cleanup of the run prefix.
  - This is a safety fix with no surface: `install_app_effects` turns it on, and Cancel cancels the
    request.
- **Not needed:**
  - `nsh_base::plot` is unchanged, so the charts stay as they are.
  - The new `MenuBar` would undo app-native.md's primary-menu design.

### What OpenDAL 0.59.5 offers that oprobe does not use

- **Layers:** none of the unused layers is a tuning remedy.
  - The metrics, otel, prometheus, fastrace and tracing layers report per operation and per fetch.
    oprobe-trace records each request's stages, so they would duplicate it more coarsely, and
    v6.md §1 rules out a monitoring system.
  - `route` and `immutable-index` change the topology, not the tuning.
- **Options:**
  - **`ReaderOptions::prefetch`.** With prefetch 0, chunks that are done but not yet read keep their
    concurrency slots, so one slow chunk at the head of a concurrent reader stalls the others.
    - That is the stall `small_ranges` → `read.concurrent` is meant to remove.
    - **9.12:** let `prove`'s `read.concurrent` sizing set prefetch with it. No new key.
  - **Copy chunk and concurrency:** not tuned today; a minor workload. Skip.

### What OpenDAL 0.60 (unreleased, on main) brings

**New layers:**
- `HedgeLayer`: races a slow stat or read without abandoning the first attempt.
- `AimdLayer`: paces requests adaptively; backs off on `RateLimited`; honours `Retry-After`.
- `CacheLayer` with a Foyer service: caches by chunk, with a TTL and a policy.

**Breaks oprobe will face:**
1. **`FoyerLayer` is deprecated in favour of `CacheLayer`.**
   - `layers.cache` (`build.rs:318`), its sizing (`build.rs:336-396`) and both cache observation
     layers need rework.
   - Gain: chunked caching ends the rule "`FoyerLayer` fetches whole objects", so range-heavy
     workloads can prove a cache too.
2. The Tokio executor moves to `opendal-executor-tokio` (`upload.rs:632`, `shield.rs:475`).
3. **Simulation becomes opt-in** (`auto-simulate`).
   - oprobe builds OpenDAL without its default features. Without `auto-simulate`, suffix reads and
     recursive lists would stop being simulated, and the measurements would change silently.
   - It must be enabled on purpose and tested.
4. MSRV goes to 1.95. oprobe-trace's published floor, 1.91, must rise.
5. New struct fields; OpenTelemetry 0.33 (above).

## 3. The major: debt only a major can pay

All checked in the code:
- **The SLA is dead but still in the contract.**
  - `--set max_error_rate` is refused ("oprobe 6 has no SLA", `spec.rs:800-808`).
  - Yet `Profile.sla`, `Sla`, `SlaInfo` and `SlaVerdict` remain in `report.json`.
  - A breach can still make the verdict critical (`model/build.rs:119`).
  - `SlaVerdict.enforced` still describes an exit code 3 that v6 §1 removed.
- **Units:**
  - `report.json` alone has 27 `_pct` fields on a 0–100 scale, against the `_ratio` rule.
    9.8 put off renaming them "to the next report major".
  - The published crate is inconsistent: `reused_pct` at `recorder.rs:1979`, `reuse_pct` at
    `:1999`.
  - Some numbers carry no unit in their name (`rss_mib`, `dialed`).
- **A reserved field:** `RemovedRuns.dry_run`, "Reserved, and removed at the next major"
  (`app/runs.rs:821`).
- **The v6 contract against the code:**
  - `OperatorSpec` was to replace `TargetSpec` and `Knobs`. They still appear in 90 and 52 places,
    and `EffectiveKnobs` is in oprobe-trace's public API.
  - The source is 98k lines against v6's 25–30k target.
- **The CLI:** a hidden `--warmup` duplicates `--set warmup`, and a hint names the hidden
  `--config`.
- **oprobe-trace, the one published crate:**
  - Its version moves with the workbench, so every major breaks embedders whose API did not change.
  - It has never been published. The release job "Publish oprobe-trace to crates.io" passes only
    because `CARGO_REGISTRY_TOKEN` is not set: it skips with a warning (`release.yml:493-497`), and
    crates.io answers "crate `oprobe-trace` does not exist". That takes an owner action, a token,
    not a major.
  - `__internal` changes `non_exhaustive`.
  - Synthetic-workload types (`OpenLoopStats`, `Phase`) are public.
  - A trace is read only by the oprobe that wrote it.

## 4. Product gaps no minor could close

| Gap | Decision |
|---|---|
| **Verify in production.** A trace records the client's settings but not its layers, so a trace taken after a deploy can never verify a proof: 9.10's Verify needs a run. | **Yes**, in 10. It closes the loop where SREs work. |
| **An adaptive remedy for a quota that moves.** `throttling` and `rate_limit` are proved with a fixed `concurrent_limit.http`, sized from rate × latency. 9.10 measured how often a changing limit misreads (`timevarying`, 1 run in 20). | **Yes**, with OpenDAL 0.60's `AimdLayer`, as a remedy, not as a fifth limit model. |
| **A stall that hedging fixes without cancelling.** `TailCutLayer` cancels and re-issues; `HedgeLayer` races. | **Evaluate in the lab first.** One finding, one remedy: hedge replaces `tail_cut` for reads and stats only if prove shows it better at equal cost. |
| CI regression gate, trends, baselines, a $ cost model | **No.** v6 §1 lists each as "what oprobe is not", and `prove`'s exit 3 already says "this change is worse". |

## 5. Recommendation

### 9.12 (now; no break, no surface)

1. rustls 0.23.47, nsh 0.8 with system quit requests, jsonschema 0.64.
2. `read.concurrent` sizing sets `ReaderOptions::prefetch` with it, measured in the lab first.
3. The open items 9.10 and 9.11 deferred:
   - A3 (`timevarying` read as an in-flight limit, 1 run in 20);
   - R1 (macOS bandwidth, once CI shows the new diagnostic).

### 10.0 (once OpenDAL 0.60 is released)

The breaks then arrive together, once: OpenDAL's, MSRV, the formats.

**Theme A. One contract, cleaned up.**
- **Remove:**
  - the SLA (verdicts come from findings alone);
  - `dry_run`;
  - `TargetSpec` and `Knobs`, folded into `OperatorSpec`;
  - the hidden `--warmup`.
- **Rename:** `_pct` to `_ratio`, and add units to the bare names.
- **Formats:** report, run and prove become `/10`.
- **Keep `oprobe.operator/6`:** op.toml files are users' own files, in their repos.
- **Migration:**
  - stored 9.x runs need 9.x to view them (9.3 set this precedent);
  - the CHANGELOG carries a field-rename map.

**Theme B. oprobe-trace 1.0.**
- Version it on its own line, publish it to crates.io, and prune its public types.
- `__internal` no longer changes `non_exhaustive`.
- Promise that oprobe N reads traces of N−1: production traces cannot be taken again.

**Theme C. Verify in production.**
- The trace records the operator's layers: one `Config` method and one additive `service.layers`
  field.
- `show before.oprobe after.oprobe` then prints what the prove expected and what production
  observed. This is "observed, not proven": the traffic differs, so it gives no interval.

**Theme D. OpenDAL 0.60.**
- **The forced migrations:**
  - `CacheLayer` replaces `FoyerLayer`;
  - the executor crate;
  - `auto-simulate` enabled on purpose;
  - OpenTelemetry 0.33.
- **The adaptive remedy:** `AimdLayer` for `rate_limit` (and `throttling` where the quota moves),
  each finding keeping one remedy.
- **Hedging:** a lab evaluation against `tail_cut`.

**Not in 10:**
- no new command (`show --rm` and `show A B` stay);
- no `--set` namespaces;
- no new findings or presets beyond the remedies above;
- no CI gate, trend or $ model;
- no line-count target for its own sake: the removals are the payment, and v6 §4's target is
  amended honestly.

### Owner decisions needed

1. Wait for OpenDAL 0.60 for 10.0 (recommended), or do Themes A–C on 0.59 first and take 0.60 in a
   later major.
2. For Theme A: is "view 9.x runs with 9.x" acceptable, or should 10 read `report/7` once?
3. For Theme B: publish oprobe-trace 1.0 to crates.io under a version line of its own.

## 6. Owner decisions (2026-12-03)

1. **10.0 waits for OpenDAL 0.60**, so that its breaks, MSRV and the formats change once. 9.12
   goes first.
2. **No compatibility with earlier versions or their data in 10.0.**
   - 10 does not read `report/7`, `run/7`, `prove/9` or `trace/9`, and has no migration reader.
   - Stored 9.x runs are viewed with 9.x.
   - Theme B's "N reads N−1" promise for traces starts with 10's own format.
3. **oprobe-trace is not published to crates.io for now.** Theme B keeps its own version line and
   the API pruning; publishing waits for a `CARGO_REGISTRY_TOKEN`.

## 7. What 9.12 did

1. **Dependencies: taken.**
   - rustls 0.23.47, jsonschema 0.64.1, and pin-project-lite 0.2.19 (0.2.18 was yanked, and
     `cargo deny` failed on it).
   - nsh 0.8. A system quit request (logout, shutdown) now goes through "Stop and Quit" on every
     platform, and Cancel cancels the request.
2. **`ReaderOptions::prefetch`: rejected, with numbers.**
   - Lab: `lab://stragglers`, the `large-objects` preset, `read.concurrent=8`, 1 MiB chunks.
   - Prefetch 0 and prefetch 8 gave the same result: 581 MiB/s and 18.2 ops/s.
   - A head-of-line chunk does not hold enough slots to matter at the sizes `prove` picks, so a
     second knob would add surface with nothing to show for it. `read.concurrent` stays the only
     remedy.
3. **A3 (a `timevarying` quota read as an in-flight limit): still deferred.**
   - The tried rule: a cap needs at least 70 % of refusals at the high in-flight level.
   - It broke a real cap. With client skew (3 ms late, 40 ms backoff), a real cap shows only
     11.7 % of its refusals at the high level.
   - Measured:
     - `lab://throttle`: 84–93 % at 8 in flight;
     - `timevarying` misreads: 54–58 % at 4;
     - the parquet case in CI: 0.777.
   - The shares overlap, so no threshold separates the two. 10.0's `AimdLayer` remedy covers a
     quota that moves either way.
4. **R1 (macOS bandwidth): no new occurrence** since 9.10 added its diagnostic.
5. **A new macOS flake, fixed without a retry.**
   - `parquet_ranges_are_fetched_concurrently` failed on main once.
   - One 1 s candidate trial lost 0.6 s to a runner stall (42 operations, against 156–162 in its
     other trials).
   - That prove now runs 2 s trials, as 9.9 did for R2.
