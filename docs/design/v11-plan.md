# oprobe 11 — review of 10.1, and evaluation of the next major

Status: decided 2026-12-12: everything ships in one release, 11.0 (§8). The defaults of §9
stand unless the owner overturns them. Implemented 2026-12-13 on PR #61; what shipped short of
the plan is in §10.

## 1. How this was evaluated

**Five read-only reviews of main at `ef58664` (10.1.0)**, each checked against the code at the
lines given. Their evidence (scripts, captures, timings) is in the session's scratch directory, not
in the repo.

| Review | Scope |
|---|---|
| Core | Correctness of analysis, prove, store, guard, errors; debt only a major can pay |
| Dependencies | Every direct dependency against crates.io; OpenDAL and nsh upstream; the storage services; CI images and actions |
| Charts | Every chart in the app and the CLI; data that is not charted; the toolkit |
| App | Native conventions (macOS, Windows 11, GNOME); polish; speed, measured |
| Product | The loop walked with a release binary against the lab; CLI, schemas, docs; CI, flakes, release |

**What was checked by hand afterwards** (each reproduced or read at the line):
`errors.rs:446`, `prove.rs:2356`, `verdict.rs:28-31`, `selfobs.rs:166`, `tlsinfo.rs:76`,
`store.rs:1842-1860`, `kit.rs:88-108`, `runs.rs:931`, `sidebar.rs:254-284`, `schema.rs:13`,
`events.rs:19`, `lab/mod.rs:372`, `embedding.md:318-321`, `llms.txt:5`.

**One claim was rejected:** "`ReaderOptions::prefetch` was never done". 9.12 measured it and did
not take it (581 MiB/s either way, CHANGELOG 9.12 "Evaluated and not taken").

**The rule for a major (v6.md §1, §6) is unchanged:** only a major may break the contract; it must
remove as much as it adds; it needs evidence.

## 2. Wrong results today (fixed first: M1)

These give a user a wrong number, a wrong finding or a wrong code. None needs a break.

| Id | What | Where | Evidence | Fix |
|---|---|---|---|---|
| **W1** | `run --prove` and the brief's `next` prove the first provable finding, whatever its confidence | `app/run.rs` ranking | `lab://noisy`: low-confidence `throttling` proved before high-confidence `errors`, 12 pairs, 71 s, inconclusive. `lab://uplink`: `small_ranges` before `slow_multipart`, 103 s, inconclusive | Rank by confidence, then cost; never auto-prove a low-confidence finding; after an inconclusive proof, `next` offers the next finding. One test per lab: `run lab://X --prove` with no FINDING |
| **W2** | The trade-off gate tests the secondary metric at every pair with a fixed-sample interval | `app/prove.rs:2743,2762,2959,3518-3530` | Simulated as coded, goodput truly unchanged: 6.3 % false `trade_off` at 10 % noise (design: 2.5 %) | Gate the secondary with `AbTest`'s sequential boundary, or only at the last look; Monte-Carlo test beside the verdict tests |
| **W3** | rustls 0.23.49 (2026-12-11) makes every TLS 1.3 handshake count as a HelloRetryRequest | `oprobe-trace/src/net/tlsinfo.rs:76` (`kx_starts >= 2`) | 0.23.49 sends two key shares (`X25519MLKEM768`, `secp384r1`); `tests/depth.rs:89` fails with `hrr: true`. Locked 0.23.48 is safe, but an embedder resolving fresh is not | Count the initial shares through a `KeyShareSelector` (`fidelity.rs:572`), `hrr = kx_starts > initial`; then take 0.23.49 |
| **W4** | `client_bound` blames the client at 8 % CPU | `engine/selfobs.rs:166` (lag p99 > 5 ms alone saturates); `findings.rs:2143` cause text | `lab://throttle`: "client was saturated (CPU 8 %)", scheduling lag p99 5.8 ms | Say which bound fired ("the client's scheduler lagged 5.8 ms", not "the client process set the pace"); require lag to be sustained, not one p99 |
| **W5** | A local filesystem error is reported as `auth.denied` with the credentials hint | `errors.rs:446` | `OPROBE_DATA_DIR=/sys/kernel/oprobe oprobe run memory://` → `auth.denied` | Classify store and config I/O where it happens (hint names `OPROBE_DATA_DIR`); PermissionDenied → `auth.denied` only under an `opendal::Error` |
| **W6** | `knee()` panics on a NaN objective | `app/prove.rs:2343-2357` (`expect("the best is within itself")`) | Read; a zero-length window gives NaN goodput | Filter `is_finite()`, compare with `total_cmp` |
| **W7** | A NaN anywhere makes a stored run unreadable ("damaged") | `store/runs.rs:350`; serde_json writes NaN as `null` | Read | Sanitize on write; property test |
| **W8** | Welch's t drops to 1.96 above 30 degrees of freedom | `analysis/verdict.rs:28-31` | Up to 4 % too narrow for df 31–120 | Table to 120, then the asymptotic series |
| **W9** | Percentiles may come from rows missing up to 1 % of operations | `model/build.rs:56-63` | If the missing 1 % are the slowest, p99 reads near p98 | Tolerance below 1 − q, else keep the histogram |
| **W10** | A no-op change can be "proven"; HTTP-only paths are accepted where they do nothing | `prove` plan | `memory://` + `layers.concurrent_limit.http=4` → `improved +12.8 %` once (then twice inconclusive); `http.version=h1` on `memory://` planned silently | Refuse `http.*` and `concurrent_limit.http` on non-HTTP services; warn on proving a client-bound run |
| **W11** | S3 Express session requests count as GetObject | `oprobe-trace/src/record.rs:446-459` | reqsign sends `GET /?session` through the transport | Classify as `Control` |
| **W12** | The prove ETA is 2–3× pessimistic | prove plan | 5 of 11 lab proves finished before the ETA's lower bound (throttle: 38 s against "1m25s – 6m2s") | Seed from the measured trial overhead (window + ~0.5 s) |
| **W13** | The terminal heatmap hides the straggler band, the `tail_stragglers` evidence itself | `ui/heatmap.rs` `paint_heat` | `lab://demo`: ~24 ops/s at 200–500 ms each second, drawn only in the first column | Half-cell minimum fill in the terminal; a lightness ramp, not alpha |

**And the lab flakes, at their root (P1-2 of the core review):**
- `capacity.rs:200` and its copy `limits.rs:87` end a request at send + TTFB; the lab holds its
  slot until the body is sent (`lab/mod.rs:1175-1180`). The client both trails (body) and leads
  (its start stamp precedes the send).
- `BURST_GAP_US = 250`, `BURST_SPAN_US = 1000` are fixed; a loaded runner spreads a wave over
  milliseconds.
- `tests/capacity.rs:93-97` states the false invariant "the client's level never trails".
- **Fix:** one interval and one level kernel for capacity and limits, ending at the body; burst
  windows scaled by the run's measured scheduler lag; the lab echoes its true in-flight level in a
  header so tests assert against the server, not against a guess.
- Found while fixing it (M1): a PUT's send ends once its body is in the socket buffer, so the
  bandwidth fit read buffered uploads as a shared cap on a loaded runner (`lab://uplink`:
  `bandwidth_cap`); an upload now lasts until the first response byte. With every core busy,
  `lab://uplink`'s loopback reads once fell below the link-speed guard and `small_ranges` ranked
  first (1 run in 9); the large-read branch now requires per-stream rates that do not fall as
  streams are added (slope of ln rate on ln streams above −0.5).
- In the last 30 CI runs, 6 failed in 7 lab tests unrelated to the change, one on the commit that
  released 10.1.0. The release published anyway (§7).

## 3. Dependencies and services

### Take (M2; lockfile or CI)

| Item | Decision |
|---|---|
| tokio 1.54.1 → 1.54.2 | **Take.** Runtime panic-safety fixes |
| rustls 0.23.48 → 0.23.49 | **Take after W3.** Its new `kx_selector` is the post-quantum default reqwest users will send, so oprobe should measure it, not pin around it |
| `deny.toml` | Remove the five stale `ignore` entries (cargo-deny: advisory-not-detected), including RUSTSEC-2023-0071 now that rsa 0.10 is locked |
| fake-gcs-server, Azurite | **Pin** by digest (`ci.yml:233,235` run `latest`; Azurite 3.38 changed its default API version, list tokens and If-Match on a missing blob) |
| taiki-e/install-action 2.91.0, action-gh-release 3.0.5 | Take |
| A note in the safety docs | GCS soft delete (7 days by default) and S3 versioning keep the deleted run prefix billable |

### On release

- **OpenDAL 0.60.1** (rc.1 tagged 2026-12-11): RetryLayer keeps permanent statuses (#9695),
  ConcurrentLimitLayer skips the HTTP wrapper when unset (#9686), TailCutLayer rewritten (#9687),
  GCS listing speed-ups. Take, then re-run the convergence suite (the tail-cut messages that
  `engine/ops.rs:640` matches are unchanged, but the layer is new).
- **nsh:** main is 456 commits past 0.9.0, with terminal fixes, but no tag. Hold.

### With the major

- **MSRV stays 1.97.** The reason for 1.99 was its per-member `default-features` override, to end
  oprobe-trace's private copies of the hyper-util and tokio specs. Checked in a scratch
  workspace: 1.99 accepts a member's `default-features = false` but still adds the workspace
  entry's `features`, so it would not have ended them. Both crates have no default features, so
  the workspace entries now pin only the version and each member names its features (11.0,
  M2); that works on 1.97, and no other 1.98–1.99 feature is used.
- **Write checksums as workload realism.** AWS SDKs send CRC32 by default since 2025; OpenDAL can
  send CRC64NVME (`WriteChecksum`). A profile of OpenDAL that never checksums understates what a
  checksumming client pays. The lab supports crc32c only (`lab/mod.rs:877-905`). This is a
  workload knob, not a remedy; owner's call (§9).
- **A maintained S3-compatible server in CI.** MinIO's repository says it is no longer maintained.
  Candidates OpenDAL already has schemes for: RustFS, Garage, SeaweedFS.

### No

- `services-gcs-grpc`: bypasses `HttpTransport`, so oprobe-trace would see no stages.
- reqwest `http3`: needs an unstable cfg; S3 serves HTTP/1.1 anyway.
- `ReaderOptions::prefetch`: measured in 9.12, no gain.

## 4. Charts

oprobe draws with its own kit (`ui/chart.rs`) on the nsh canvas, in the window and the terminal
alike. Keep it: `nsh_base::plot` 0.9 has no log scale, no brushing or linked cursor, no legend and
no terminal-aware labels. Two pieces are worth borrowing: `Bar` (stacked, horizontal) and
`DivergingScale`.

**What is strong:** the linked timeline (cursor, range selection that recomputes the page, keyboard
steps), the heatmap linked to it, the log–log tail plot, the prove convergence plot.

**What is missing or misleading:**
- Only 7 of 14 finding codes have an evidence chart. None for `cold_connections`,
  `slow_multipart`, `metadata_cost`, `client_bound`, nor for queueing-only `throttling`
  (`view.rs:2662` returns `None` with nothing throttled).
- A prove's secondary metrics have no interval: one text line.
- At ~950 ops/s, p99 and p99.9 over time are "too few" in every interval and draw as dots.
- The throttle and error shading becomes a grid in the terminal and says nothing when every
  interval throttles.
- Concurrency dots at levels with five requests weigh as much as levels with thousands.
- Colour-blind (deuteranopia, light theme): `stage-download`/`stage-client` ΔE≈2,
  `series-a`/`chart-2` ΔE≈2 (Compare's runs 1 and 4), `warn`/`crit` ≈5. `stage-queue` #c99400 is
  2.7:1 on white (WCAG graphics: 3:1).
- Accessibility summaries name the axes but not the fact (the limit, the p99, the interval).
- Data never charted: DNS/TCP/proxy/TLS per request (merged into "connect"), per-API stage
  quantiles, Retry-After asked against backoff taken, the competing limit models and their BIC,
  change points and segment rates, the queueing fit, what prove expected against what a verifying
  run observed.

**The plan, ranked (every chart answers a question about one remedy, within one run):**

| # | Chart | Question | Cost |
|---|---|---|---|
| C0 | Fix what misleads: heatmap fill (W13), merge intervals until a quantile has enough operations ("p99 per 2 s"), a hatched strip for throttles instead of full-height bands, palette by lightness and ≥ 3:1, dash patterns for Compare's runs, accessibility summaries that state the fact | — | S |
| C1 | **Prove as a forest plot**: one row per metric, the change with its 95 % interval, the noise floor, zero. The CLI gets `├──●──┤`. Needs `SecondaryMetric.interval` (W2 computes it) | Did it help, by how much, at what cost? | M |
| C2 | **Every finding gets its evidence**: queueing TTFB per in-flight level with the fitted curve; `rate_limit` per segment with change points; `bandwidth_cap` by direction; `cold_connections` (new connections/s with connect p99); dots weighted by sample count | Why this finding? | M |
| C3 | **The request waterfall on a time axis**, DNS/TCP/proxy/TLS split, marks for upload-acked, Server-Timing and Retry-After; "stage p99 by API" as stacked bars | Where did this request's time go? | M |
| C4 | Throughput against concurrency with the fitted limit, weighted by time at each level; the sizing sweep shares its x axis | Where is the ceiling? | M |
| C5 | Timeline: change points and segment rates on the requests and throttle charts | When did the limit move? | S |
| C6 | Compare: per-stage change as diverging bars; the prove's expected interval against the observed change | Did production get what prove promised? | S–M |
| C7 | Tail plot overlaid by API or verb; a shaded "at least" region for arrivals that never started | Whose tail is it? | S |

**Not proposed:** live dashboards, trends or history, cost charts, flame graphs, RTT against TTFB,
HTTP/2 streams. v6 §1: oprobe is not a monitoring system.

## 5. The app: native, polished, fast

### Speed, measured

Release build, opt 3 without LTO, 4 vCPU under load; CPU times are the reliable figures.

| What | Today | Target |
|---|---|---|
| Open a run of 513,599 operations (33.7 MB) | **1.86 s**, of which 1.65–1.75 s decode (`app/runs.rs:931` decodes every row first) | First paint ≤ 100 ms from the report; rows fill in behind |
| Select a time range on that run | **263–287 ms on the UI thread** (`profile.rs:63-69` scans every row) | ≤ 16 ms on the UI thread; off-thread recompute |
| Move down one run (60–90k operations) | 400–570 ms CPU, a "Loading…" page between | ≤ 50 ms with a cache hit |
| Shift+↓ into Compare | 600 ms CPU; every run reloaded serially (`store.rs:1500-1535`) | Parallel, cached, reduced models |
| Memory, big run open | 602 MiB (~1.1 KiB per operation) | ≤ 250 MiB |
| Sidebar with 600 runs | 23.6k mount items, rebuilt on every refresh (`sidebar.rs:254-284`) | Virtualized, keyed |
| Start until the sidebar shows (600 runs) | 60–90 ms CPU, list read on the UI thread | Unchanged or better, off-thread |
| Windows first render | `cmd /C ver` spawned synchronously (`kit.rs:88-108`) | `RtlGetVersion` |
| Profile ⇄ Operator | 10–15 ms | Keep |

**Measured (11.0, M4)**, 637k operations and 637k requests (114 MB decoded), 4 vCPU, opt 3
without LTO: the whole read took 1.51 s, of which 0.76 s was the stable sort of row structs and
0.38 s the segments' JSON; segments now decode on worker threads and rows sort by key (0.46–0.53 s).
The report alone reads in 0.4 ms from the index at the end of the file (78–99 ms for a 10.x file,
read through without parsing segments). A range of a tenth of that run took 174 ms on the UI
thread, now 128 ms off it; the whole run 1.57 s, now 0.97 s (`apis` and `hot_keys` dominate;
`apis` in one pass is 121 ms). The rows of that run hold 336 MiB: `ReqRow` is 304 B × 637k
(185 MiB) and `OpRow` 192 B × 637k (117 MiB) plus 35 MiB of keys; none of its requests carries
an id, an error or TLS detail, so the cost is the fixed-width fields (ten `u64` timings, a
`SocketAddr`, `Cow`s), which a columnar layout (D9) narrows. The sidebar makes under 60 rows of
a 200-run history (it made all 200); a run opened again is shown from the model cache.

**The work, by value:**
1. **Open from the report, rows later.** The report and sidecar draw the lead, findings and
   timeline; the row-based sections (waterfall, drill-down, heatmap cells) fill in when the rows
   arrive. Decode the file's blocks in parallel.
2. **A model cache** keyed by run id and mtime (LRU, a few runs), shared by Profile and Compare.
   Cancel stale loads, not just drop their results (`load_seq`); wait ~100 ms after a cursor move.
3. **Ranges off the UI thread** (`jobs::off_thread` with a sequence number), over a per-verb
   time-bucket index so a range is a slice, not a scan.
4. **Rows in columns.** 1.1 KiB per operation is the row structs; a columnar layout (struct of
   arrays) is both the memory and the range fix. A run-file change, so it belongs to the major (§6).
5. **The sidebar on nsh's `list()`** (`nsh-core-0.9.0 virtual_list.rs:242`) or keyed `each()`;
   stop rebuilding per stored prove trial.
6. **The store off the UI thread**: one index file instead of reading every sidecar and parsing
   every prove (`store/runs.rs:542`, O(runs × proves) matching at `app/runs.rs:195-230`); watch
   with file notifications or the directory's mtime instead of a stat per file per second.
7. Small: `i18n::find` is a linear scan of 624 entries per lookup (`i18n.rs:130-136`).

**A speed budget in CI:** the headless UI test asserts mount and layout counts (nsh `WorkCounts`)
for "open the big run" and "select a range", so the gains cannot rot.

### Native conventions, ranked

1. **macOS notifications never ask for permission** (`store.rs:1842-1860`; nobody calls
   `request_notification_permission`), so they likely never show. Clicking one should open the run
   (`next_notification_press`); the Dock badge (`set_badge`) can count finished jobs.
2. **Screen readers.** The sidebar listbox lacks `accessibility_active_descendant`, so ↑/↓ are
   silent. No element uses Header, Toolbar, Table, Row, Cell or ProgressBar; section headings
   should be headers with a level, meters and job status progress bars.
3. **Keyboard.** Shift+F10 and the Menu key open no context menu on the list; F10 opens the primary
   menu only in the terminal (GNOME expects it in the window); no F1. Focus does not come back after
   a context menu, alert or dialog closes. Type-to-jump covers only a–z and 0–9. Take the two nsh
   0.9 items evaluated earlier: `on_key_char` and `focus_past`/`input_modality`.
4. **Window title** is always "oprobe" (`shell.rs:375`): name the run and operator.
5. **Undo a delete** with ⌘Z/Ctrl+Z (today Edit ▸ Undo is text-only, `menus.rs:250`); after a
   delete select the neighbouring row, not the newest; Delete items `MenuItem::destructive`.
6. **Window state.** Restore size and maximized on Linux; restore the last selected run everywhere.
7. **macOS menus.** The system's Enter/Exit Full Screen toggle; Bring All to Front; Help search.
   No hover highlight on sidebar rows or fading buttons on macOS.
8. **Dialog dimming** lightens the window in dark mode (foreground at 18 %, `dialogs.rs:69-73`):
   black at ~30 %, none on macOS.
9. **Accent and contrast.** The accent is fixed `#0a6ccf`; the system accent and High/Increase
   Contrast are ignored. nsh 0.9 exposes neither: **an upstream request.** Secondary text on the
   macOS selection is 3.3:1; raise to 4.5:1.
10. Drag and drop: promised files are ignored; Windows UNC `file://server/share` comes out
    relative.
11. zh-Hant, zh-TW, zh-HK get Simplified Chinese. Either a zh-Hant catalog or fall back to English
    for them; owner's call.

### Polish

- **Loading:** keep the old page dimmed and show progress only after ~150 ms, on every page alike
  (today Profile and Compare blank the page, Operator shows the old run with no sign).
- **Copy:** "Open a run from Runs" names a page that no longer exists (`i18n.rs:535`, zh 1442);
  name only this platform's modifier key; "running 0:05" capitalized; 复制, not 拷贝, off macOS;
  one spelling of Operator in zh; a space before % only where the locale wants it.
- **Spacing on the 4 pt grid** (3, 5, 6, 10, 14 today); the content inset and control heights as
  `app-native.md:139` says (24 vs 20; 30/32 vs 32/34).
- **New Run:** labels wrap instead of truncating at large text; Concurrency gets its own row;
  workloads by name, not id.
- **Icons:** one style (Play is filled, the others outlined); a real chevron; symbols in context
  menus.

## 6. Debt only a major can pay

| Id | What | Where |
|---|---|---|
| D1 | **Dead contract fields** in `oprobe.report/10`: `Capacity.source`'s `Tune` and `History` are never built; `calibration_bias_ratio` is never set and documents functions that do not exist; `rate_ceiling()` is always overwritten by `reconcile` (~25 lines); `hypothesis::from_capacity` and `Capacity::finished` are 4.x fallbacks the /10 reader cannot reach (~70 lines) | `analysis/capacity.rs:157-167,660-680`, `hypothesis.rs` |
| D2 | **`schemas/events.json` describes a stream no command emits** (`EVENTS_SCHEMA` is `#[cfg(test)]`, `events.rs:19`) | Remove the schema and the format |
| D3 | **Schema ids**: `ID_BASE` is `…/schemas/9/` for `/10` formats (`cli/schema.rs:13`); report.json says "Report v7"; the `$id`s do not resolve | One base, `/11`, served from the repo |
| D4 | **Duplicate workload flags**: `-c -d --objects --object-size --rate --seed --preset --existing` and `--set concurrency/duration/…` | Keep one spelling (§9) |
| D5 | **Two in-flight level kernels and two request intervals** feed one finding, so the chart's ceiling and the hypothesis's disagree and `reconcile` widens both (`capacity.rs:331-470` vs `limits.rs:104-170`). Three quantile copies (`snapshot.rs:509`, `recorder.rs:33`, `view.rs:2405` reads off subsampled points) | One kernel each (also §2's flake fix) |
| D6 | **oprobe-trace's public API before its first publish**: `EffectiveKnobs` (v10 said it would leave), ~30 snapshot types (`lib.rs:120-133`); oprobe-core depends on `__internal` (recorder, rows, transport, the lab's TLS acceptor) | Keep `layer`, `Config`, `Handle`, `Exporter`, a `#[non_exhaustive]` `Snapshot`; rows and formats behind a versioned module; the lab's TLS out of the crate |
| D7 | **The trace compatibility promise contradicts itself**: `embedding.md:318-321` says "within 9.x … reading other versions' files is not promised"; v10-plan §6.2 says N reads N−1 | 11.0 reads `oprobe.trace/10`, tested with a checked-in 10.x trace |
| D8 | **Size**: 66.5k code lines at 10.1 against 64.6k at 9.12 (+2.9 %), where v10 planned −19 %. Largest: `app/prove.rs` 3,992 (`prove_run` ~420 lines; the v10 split never happened), `report/view.rs` 3,419, `lab/mod.rs` 2,472 (`handle_s3_request` ~700 lines) | Split prove into plan/size/ab/save; the lab's faults as a table; remove D1, D2, D4, the dead `cleanup::sweep` (~45 lines, and hazardous: it deletes any `oprobe-run-*` whose age does not parse, `cleanup.rs:120-160`) |
| D9 | **Run file rows in columns** (§5 item 4) | `oprobe.run/11` |

Also, without a break: `delete_prefix` accepts any prefix, the empty one included
(`cleanup.rs:69-104`) — assert the run or dataset prefix; `update_case` is read-modify-write with no
lock (`store/runs.rs:261`); the limits fit scans all observations once per level
(`limits.rs:779-786`, O((c+64)·n)).

## 7. The project

- **CI time:** nextest 898–1249 s against v10's ≤ 10 min; the serialized lab group is 783 s of
  898 (convergence 617 s). AGENTS.md says convergence takes "~2 min".
- **Release:** the `meta` job re-runs every test for 25.5–27.5 min before any build, then builds
  take 12–47 min per target (fat LTO, `codegen-units = 1`). A release takes 67–101 min, and it
  published 10.1.0 while CI was red on the same SHA.
- **Proposals:**
  - Release gates on the green CI run of its SHA instead of testing again (−26 min, and no release
    from a red SHA).
  - The lab group shards with `--partition` on Linux per PR; macOS and Windows run it nightly.
    Flakes are fixed at the root (§2), never retried into green.
  - Measure thin LTO against fat for size and speed; take thin if the binary is within 5 %.
    **Measured (11.0, M2), x86_64 Linux, the app build, 4 vCPU:** thin builds in 663 s against
    fat's 951 s, but its binary is 68.2 MB against 62.2 MB (+9.5 %), it decodes a 637k-operation
    run in 1.32 s of CPU against 1.24–1.27 s, and `memory://` at `-c 8` ran 128k ops/s against
    135k. Fat stays.
- **Coverage:** four remedy paths have no convergence test: `layers.throttle.bandwidth`,
  `http.version`, `layers.timeout.op`, `read.chunk`.
- **The lab:** 12 of 18 scenarios are hidden (`lab/mod.rs:372`), every lab for a 10.0 finding among
  them, and none is in the docs. `lab://listing`, `lossy` and `dial` find nothing with their
  default workload.
- **oprobe-trace is still unpublished**, and the crates.io job shows green without a token. It
  should fail visibly.
- **Docs drift:** `run --prove`, 10.0's headline, is absent from both READMEs, getting-started,
  concepts and app.md. README.zh-CN's finding table lags (no `metadata_cost`, old prove output).
  `llms.txt:5` says "oprobe never prompts", but a terminal run asks "prove it now? [Y/n]".
  `reading-the-profile.md:179-182` still says 9.x. SKILL.md: `run` prints `runs[].brief`, not
  `findings[]`; `trade_off` also prints the diff. A test that requires every catalog code in both
  READMEs.

## 8. Plan: everything in 11.0

**Decided 2026-12-12 by the owner: no 10.1.1, no 10.2. All of §2–§7 ships in one release, 11.0.**
The breaks (formats `/11`, the columnar run file, the pruned oprobe-trace API, one spelling
per knob) arrive with the fixes, once. Work lands in order, each milestone green before the next:

| Milestone | Content |
|---|---|
| **M1 Right results** | W1–W13, each with a failing test first; the flake root cause (one request interval and one level kernel ending at the body, burst windows scaled by measured scheduler lag, the lab's in-flight header, `tests/capacity.rs:93-97` corrected); the cleanup hazards (`sweep` removed, `delete_prefix` asserts its prefix, `update_case` locked) |
| **M2 Dependencies and CI** | tokio 1.54.2, rustls 0.23.49 (after W3), `deny.toml`, emulator pins, action bumps, version-only workspace entries for tokio and hyper-util (MSRV stays 1.97, §3); release gated on CI's green run of its SHA; the lab group sharded on Linux, macOS and Windows nightly; thin against fat LTO measured; the crates.io job fails visibly without a token |
| **M3 One kernel, one contract** | D1–D5; formats `/11`; schema ids that resolve; workload knobs have one spelling (§9.4) |
| **M4 Columns and speed** | `oprobe.run/11` by column (D9); open from the report with rows behind; the model cache with cancelled stale loads; ranges off the UI thread over a time-bucket index; Compare parallel and cached; the virtual sidebar; the store index and off-thread listing; `RtlGetVersion`; i18n lookup; the CI speed budget (`WorkCounts`) |
| **M5 Charts** | C0–C7, with `SecondaryMetric.interval` |
| **M6 Native and polish** | §5 native 1–10 and the polish list, both languages |
| **M7 oprobe-trace 1.0 and smaller** | D6–D8: the pruned API, its own version line, reading `oprobe.trace/10` tested, the lab's TLS out of the crate; prove split, the lab's faults as a table; the four missing convergence tests; hidden labs documented and each default workload showing its fault |
| **M8 Docs and release** | §7 docs drift with the README parity test; CHANGELOG with a rename map; version 11.0.0 |

**Targets that make "极速" measurable:**

| Measure | 10.1 | 11.0 |
|---|---|---|
| Open a 500k-operation run, first paint | 1.86 s | ≤ 100 ms |
| Range selection, UI thread | 270 ms | ≤ 16 ms |
| Memory, 500k operations | 602 MiB | ≤ 250 MiB |
| Run-to-run switch, cached | 400–570 ms | ≤ 50 ms |
| CI tests (Linux, per PR) | 15–21 min | ≤ 10 min |
| Release, end to end | 67–101 min | ≤ 50 min |

## 9. Decisions

Taken as defaults so the work does not wait; the owner can overturn any of them.

1. **The real-cloud calibration corpus:** out of 11.0. It needs owner-held accounts and a budget;
   the docs say plainly that the evidence is from the lab and emulators.
2. **The crates.io token:** an owner action. 11.0 makes the publish job fail visibly without it
   instead of passing green.
3. **Write checksums:** no knob (v6 §1, keep it small). The lab learns CRC64NVME so a user's own
   checksumming operator is measured, not refused.
4. **Workload knobs:** the flags (`-c -d --objects --object-size --rate --seed --preset
   --existing`) stay; `--set` keeps only the keys without a flag, and refuses the others with a
   hint naming the flag.
5. **zh-Hant:** stays on the Simplified catalog (readable, and complete); no third catalog.
6. **Upstream nsh:** the system accent, high contrast and the missing macOS menu roles are
   requests to nsh, not oprobe work; 11.0 uses what 0.9 has.
7. **The nsh updater:** deferred (only 0.7.x upstream).

## 10. Outcome (2026-12-13)

M1–M8 are in. Short of the plan, each stated where it is not met:

- **D9, rows in columns in memory:** `oprobe.run/11` is columnar on disk; in memory the rows stay
  `OpRow`/`ReqRow` structs. A big run holds 429 MiB open and 133 MiB closed (10.1: 787/483) against
  the 250 MiB target. Struct-of-arrays rows touch ~320 sites in 27 files; narrowing fields alone
  saves ~13 % (u32 timings saturate past 71 min). Decided 2026-12-13 by the owner: 11.0 ships as
  it is, and in-memory columns move to 11.x.
- **Charts (M5):** C3 draws no upload-acked, Server-Timing or Retry-After marks on the bars; C4 has
  no separately fitted throughput curve; C6's per-stage diff needs both runs' rows; C7 has no API
  overlay on the tail.
- **Native (M6):** nsh 0.9 has no Bring All to Front, Help search, system accent or contrast API,
  and its destructive style is iOS-only (§9.6).
- **Convergence (M7):** `http.version` and `layers.throttle.bandwidth` have no convergence test:
  the lab has no fault that either remedy fixes measurably.
- **Quantile marks (D5):** a per-verb distribution read from heatmap rows, or one on the histogram
  while the table reads exact rows, anchors its marks to the table only when the value lies in
  the bin that reaches its rank.
- **oprobe-trace 1.0.0** has its own version line (D6); it is not on crates.io until the owner sets
  `CARGO_REGISTRY_TOKEN` (§9.2).

