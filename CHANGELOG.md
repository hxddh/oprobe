# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## v18.5.0 — 2027-01-01

What oprobe says of programs that were not written for it: sccache, rustic, iceberg-rust and a Parquet reader were profiled, and every
wrong answer corrected. No command, flag, page or finding is new, and files of 18.x open unchanged. oprobe-trace is 1.7.0. The
design notes are `docs/design/v18.md` §11.

### Fixed: conclusions

- **An application's read answered "not found" is no failure**: a cache's misses were "33 % of operations failed", and hid the failures that
  were real. They are counted apart.
- **`repeated_reads` counts bytes that were read before**, not objects asked for twice: an index read in parts, or a backup, was told to
  add a cache.
- **Before and after are compared by the unit of work whenever it is labelled** (20 units; 200 for the p99), and it says so when they
  cannot tell. 18.4 fell back to single operations, and called queries that got faster "worse".
- Failures that a retry would end lead the profile, before "the run cannot be judged".
- A replay "matches the recording" only as far as its numbers are alike.

### Changed: proofs

- **A missing or exhausted `RetryLayer` is proved**, on how many operations fail. `prove` refused these runs.
- **A proof says what the change costs**: an outage the retries no longer outlast, and the requests per operation when they grow by half or more.
- **A replay fetches the ranges of one read at once, as many as the application did**: a Parquet scan took half as long again.

### Changed: for your OpenDAL

- **A trace records the OpenDAL minor**, and remedies keep to it: no `CacheLayer` before 0.60, and what the older `TailCutLayer` does
  differently is said. Printed `Cargo.toml` lines name that version.
- **Printed code says which layers to build once and share**, and [embedding.md](docs/embedding.md#build-a-layer-once) shows how, for
  libraries such as iceberg-rust that build an operator per file.
- A trace warns when 5 % of its operations or more ran outside every label.

## v18.4.0 — 2026-12-31

What 18.3 left open. No command, page, flag or finding is new, and files of 18.x open unchanged. oprobe-trace stays 1.6.2. The design
notes are `docs/design/v18.md` §10.

### Changed

- **A proof is saved without running it again**: `oprobe prove PROVE_ID --save op.toml` (or `last-prove`) writes the change of a stored
  proof that is `improved`. The `save:` line that ends a proof is that command; it repeated the whole proof.
- **A slow stretch is said beside a finding too**: "The run was not steady: from 6.0s to 7.5s …" follows what the finding says. 18.3 said it
  only of a run without findings.
- `oprobe show` gives what the client itself held back one line after the other findings, as `run` does; `--detail` keeps it whole.

### Fixed

- **A replay on macOS keeps the recorded pauses shorter than 2 ms**: they ended 3 to 6 ms late, up to 9.
- **The notes of a proof and why each step was kept or dropped read in Chinese** in the app.
- In a terminal the numbers keep their whole names ("Throttled re…"), and the requests table fits the page: a narrow one leaves out the
  bytes, the first byte and at last the status codes, instead of hiding the latency past its edge.

## v18.3.0 — 2026-12-31

What oprobe says is what happened: corrections from a second full review, from the positions of a new user, the owner of a
production trace, a reader of proofs and a user of the app. No command, page, flag or finding is new, and files of 18.x open
unchanged. oprobe-trace is 1.6.2, and the app is built on nsh 0.12. The design notes are `docs/design/v18.md` §9.

### Fixed in `oprobe-trace`

- **An `Exporter` hook may use the `Handle`**: a snapshot taken in `on_request` could hang the application.
- **Token requests (ECS, IMDS, STS, OAuth) are not storage requests.** They could become the trace's endpoint, and counted in an
  operation's requests, bytes and over-read. They are `Control` requests now.
- **The layer no longer panics on a Tokio runtime without timers.**
- A read of an earlier part of an object through the same `Reader`, such as an index after its footer, is an operation of its own.
- `compose` is an operation.
- A stream read again after an error no longer looks like the end of the object.
- Opening a reader stays cheap with thousands of them open.
- `check_range` reaches the service (OpenDAL 0.60).

### Fixed: conclusions

- **A change that makes more operations fail is a trade-off, never "improved"**, and says by how many. A run that fails more than its
  proof is not "verified".
- **`exists()` answered "not found" is no failure.** An uploader that asks first was told that 25 % of its operations failed. Files
  saved before are read the new way too. Reads of objects that do not exist say that, not "credentials".
- **Failed attempts of a trace that does not link its retries are no longer called failed operations**; the finding says what to add.
- **A run that slowed down for a while, or all along, is no longer "[OK] No finding"**: it says when and by how much.
- An outage no longer asks for a shorter retry backoff, nor slow objects for a tail cut.
- Reads under 1 MiB on slow streams are found. `slow_multipart` on a local disk and `serial_reads` of cached reads are gone.
- Findings of one severity rank by the time they cost.
- A proof names a p50 that got worse in its first sentence.
- Two production traces: an application that works one unit after another and got faster carries the same load, and fewer failures at the
  same latency read "improved".
- The curve of requests in flight says when it cannot tell, and charts no longer end in a false drop.
- `prove` with nothing to prove says what the first finding needs.

### Fixed: command line

- **A trace no longer suggests commands on its own bucket**: they name `OPERATOR`, a test bucket of the same service. *Reproduce This
  Workload* in the app leaves it empty too.
- **`prove` prints Rust that is ready to paste**: imports, the order of the layers, Cargo features and crates; after a replay, the trace's
  retry notifier and cache layer. `--detail` prints the whole operator.
- `run --replay` says whether the replay matched its recording, in its brief and in `runs[].brief.replay`.
- A data directory that cannot be written stops a run before anything is sent.
- A missing bucket, a wrong region and a refused list, write or delete each have their own message and hint. A missing bucket is
  `storage.not_found` (exit code 1), a wrong region `config.invalid` (2).
- A mistyped key in a layer's table names the closest one, `--preset` lists the presets, `--region` points to
  `--set options.region`, and `prove last-prove` names the run to prove.

### Fixed: app

- **A prove begins its page**: progress, verdict and Save come first. The case line offers the next step, and the list says which run is
  being proved.
- **A prove on real storage shows its plan first**, as a run does.
- **In a terminal the app takes the terminal's own colours**, shows only shortcuts a terminal can send, has Quit, saves an operator to a
  path you type, and keeps its buttons in view down to 50×18.
- Numbers and tables are not cut in narrow windows, and the charts over time share one plot area.
- Advice, warnings and comparisons read in Chinese. The notes and reasons of each step of a proof are still in English.
- The list of runs is one Tab stop. An opened file is listed by its name.
- A terminal's settings are kept with the window's; those saved by an earlier version in a terminal are not carried over.

## v18.2.0 — 2026-12-29

A release of corrections only: what an independent review of 18.1 found. No command, page, flag or finding is new, and files of
18.x open unchanged. oprobe-trace is 1.6.1. The design notes are `docs/design/v18.md` §8.

### Fixed in `oprobe-trace`

- **A streamed read from the local file system was held in memory whole** and handed over at the end. It streams now, as the
  untraced operator does.
- **A file left by a save that was killed stopped every later save** where the process always has the same id, as in a container.
- **A unit of work whose last call failed after its retries was not counted**, so failures of the slowest units were missing.
- **Reads of the same bytes through a shared, chunked `Reader` were recorded as one operation.** They are operations of their
  own, with their own times. The ranges of one `fetch` or one chunked read still count as one read, and so do reads of different
  ranges at the same time, which look the same to a layer.
- Two things that should have been hidden were kept: the id of a Google Cloud Storage resumable upload, as a request id, and
  the rest of a key after an apostrophe, in the text of an error.

### Fixed

- **`prove --save` into an existing file could write another operator than the one that was proved**: what the run had changed
  with `--set` was left out. It is written too, and said.
- **The app closes with its terminal.** It stayed, at 100 % of a CPU, and SIGTERM did not stop it.
- **A change that did not improve anything is no longer called proven in the app**, nor offered for saving.
- **A prove goes on while another run is shown**: its progress, its Stop and the question before quitting stay, and a second one
  cannot start beside it.
- **Requests that a timeout cut are told apart.** A timeout far longer than a request takes cut a hang (`hung_requests`: a
  shorter one). One about as long cut requests that were still being answered (`errors`: a longer one). Neither "lost
  its connection", also when a retry was answered. `hung_requests` stands when so many failed that the run cannot be judged.
- `small_ranges` on a storage without a round trip (`memory://`), where its remedy made things slower.
- OpenDAL 0.60's ThrottleLayer paces reads too: the texts said it does not. A run that its own throttle paces says so.
- A proof that stopped because more pairs could not decide it advised more pairs.
- Two production traces are not called improved without a word when the p99 may be worse.
- A mistyped `fs://` path left the directories OpenDAL had made for it.
- The hint for a missing option lost a part of its text.
- In the app, a change saved while the rows of its run were still being read went back to "proved", without its Verify.
- In the app: a run stopped by its budget says so and opens; one that cannot be read, or that was deleted elsewhere,
  leaves no page behind; New Run shows the plan of the form as it is; warnings are not drawn over the terminal.

### Changed

- The result of a proof is on the first page of its run and in `oprobe show`.
- Before is blue and after is orange in every chart of a proof.
- Chinese texts that were missing or misleading, among them the note that a steady load cannot show a limit.
- The documentation says that a save blocks, how reads are counted, and what `--dry-run` sends. The images of version 4 are
  gone, and there are current ones.

## v18.1.0 — 2026-12-29

What a proof says when an application has several troubles at once. No command, page, flag or finding is new, and files of 18.0
open unchanged. The design is `docs/design/v18.md` §7. oprobe-trace stays 1.6.0.

### Fixed

- **`prove RUN` on a replay stopped after the first change it kept.** The changed operator was faster than the recording, which
  read as another workload, so every other finding was skipped without a word. An application with refusals, failures
  and slow answers was given a change that saved 27 % where all three save 79 %.
- **A p99 that could not be told was called unchanged.** One that fell from 2 s to 55 ms was, because its interval held 0. "Unchanged"
  now takes an interval that rules out a change that matters; otherwise both numbers are given, as not settled.
- **Rare slow answers were not reported when they set the p99 of a unit of work.** With 0.3 % of the requests slow, the pages'
  p99 was 17 times their p50 and nothing was said. `tail_stragglers` is judged by the p99 of the units as well.
- A finding whose change was kept is not tried again: a proof of several changes is minutes shorter.
- On a replay: a warning about a range size it does not use, an object size its objects do not have, and a rate with 14 decimals.

### Changed

- **A replay on a service farther or nearer than production's can be proved on.** It was refused over 2 ms. When operations
  and requests are the recorded ones, the run and the proof say that the numbers are this environment's (`replay.differs`). Other work is
  refused as before.
- The engine test covers two troubles at once.

## v18.0.0 — 2026-12-28

Conclusions and proofs that hold on a real engine. 17.0 closed the loop on DataFusion for one kind of trouble;
throttling, failing requests and writes now close it as well, and a healthy service is no longer said to have a bandwidth cap. No
command, page or finding is new, and files of 17.x open unchanged. The design is `docs/design/v18.md`. oprobe-trace is 1.6.0.

### Not shown yet

- The engine ran against the local lab, not a cloud service, and no team outside this project has run oprobe on its
  own workload.
- `oprobe-trace` is not on crates.io.

### Added

- **How many units of work are in progress, and what they wait for**: the storage, a retry, or the application itself, over
  time, in `show --detail`, the JSON (`insight.unit_pace`) and the app. It says as well whether a unit starts when another is done.
- **`oprobe_trace::register`** (OpenDAL 0.60) sets up the layer for operators built from a string configuration, retries
  included: the attempts of one call are one operation, and its retries and their waits are counted.

### Changed

- **A replay keeps the application's pace.** Units of work started one after another are replayed so, not at their recorded
  times: a faster operator gets the next one sooner. 17.0 proved −53 % on a rate limit that gave DataFusion −27 %, and refused to
  prove anything on a throttled engine.
- **Ten units of work are enough** to compare a replay and judge a proof by them (30 before), and trials are shorter. With fewer, the
  result says how long to record.
- **The engine test covers five kinds of trouble**, writes included (one before), each within 15 % between proof and engine.

### Fixed

- **`bandwidth_cap` at high confidence on a service without one.** Bodies of 1 to 2 ms look slower the more run at once, because the
  client gets to them later. They have to take twice the client's own lag now. The accuracy test replays an
  engine's bursts, which show it.
- A replay that ran slower than its recording was cut at the recorded length and called another workload.
- Units of different kinds (a short query beside a long one) were taken for noise, which made proofs longer or undecided.
- A replay whose recording did not link its retries says so when it does not match.
- `field-offset` 0.3.6 was yanked; the lock file has 0.3.8.

## v17.0.0 — 2026-12-27

The loop on a real engine. DataFusion's queries are recorded, replayed, explained and proved on, and the
proven change gains in DataFusion what was proved: 70 % less time a query on the replay, 71 % in the engine. No
command or page is new, and files of 16.x open unchanged. The design is `docs/design/v17.md`. oprobe-trace is 1.5.0.

### Not shown yet

- The engine ran against the local lab, not a cloud service, and no team outside this project has run oprobe on its
  own workload.
- iceberg-rust cannot be traced as it is: it builds its operators itself and takes no layer
  ([how to go around it](docs/embedding.md#datafusion-and-other-engines)).
- `oprobe-trace` is not on crates.io.

### Added

- **What held a unit of work up.** Of each label: how many of its units waited for one slow operation, for how long, which
  operation it was, and what a typical one takes. The profile, the app's new chart (storage, held up, your own time) and
  the evidence of `tail_stragglers` say it. It is why requests with a p50 of 7 ms make queries of 450 ms.
- **`Config::declare_uri`** (OpenDAL 0.60) reads how an operator is built from the configuration that builds it, in place
  of one `declare` per setting. A proven change of layers comes in that form too (`--detail`, `diff.options`, and a
  button in the app).
- **DataFusion in CI** (`tests/datafusion`): it fails when the gain in the engine is more than 15 % of a query's
  time away from the proven one.

### Changed

- **A replay does what the application did**: listings, copies, created directories and reads of missing objects are replayed. Any
  of them, a listing above all, made a replay not match before. Renames are still left out, and said to be.
- **A proof on units of work is judged on how long one takes on average** (`unit_mean`), from 30 units on (100 before), with trials as
  long as that takes. `--objective p99` still asks for the p99.
- **"Keep the current operator" is no longer said of a proof that had too little data.** It says *undecided*, and how long
  a run or a recording would decide it.
- **`tail_stragglers` proposes a percentile that fits the share of stragglers.** At OpenDAL's p95, with 3 to 5 % slow, the
  deadline itself could land among the slow ones, and the layer then cut nothing.

### Fixed

- **A faithful replay was refused for one slow unit.** The p99 of 75 queries is the slowest of them, and one that met two
  stragglers made the replay "not match". A p99 is now compared as far as its number of units can show one, and the mean
  as well.
- `bandwidth_cap` was reported, with high confidence, where the bodies were 3 % of the time: it now needs a tenth.
- `prove read.gap` could choose a gap that merges nothing, when one slow trial misled the search (macOS CI).
- The knee of "what more requests in flight buy" skipped the levels a run held for under 0.2 s: a
  service that served its most at about five in flight could read ten. A level held that briefly is
  now read with its neighbours.

## v16.0.0 — 2026-12-26

Every number leads to its rows. The app shows all the operations and requests a run kept, and every
finding, API, heatmap cell and time range opens them on its own rows. No command, page, flag, finding or
file format is new; files of 15.x open unchanged, and oprobe-trace stays 1.4.0. The design is
`docs/design/v16.md`.

### Not shown yet

- No team outside this project has run it on its own workload, and no cloud service was measured.
- `oprobe-trace` is not on crates.io.

### Added

- **The evidence table.** Every operation and request of a run, however many: sort by any column, keep
  the failed, throttled, retried or newly connected ones, find a key, and press a row to see it
  request by request. It follows the time range selected on a chart, and says what share of the
  rows was kept.
- **Show all in a table** on a finding lists the rows it was made from. An API and a heatmap cell open the same table on
  theirs, in place of the ten slowest.
- **Find** (⌘K, Ctrl+K): a finding of the run shown, a command or a run, by typing a part of it.
- **Terms in place.** The key numbers, the stages and the findings' titles say what they mean where they
  stand, in the app's language and to screen readers.
- **Accuracy on a paused client.** A test stops the process on purpose under every lab cause
  ([accuracy](docs/accuracy.md)): none of 25 high-confidence findings was wrong.

### Changed

- The app is built on nsh 0.11, whose file dialogs it now uses.

### Fixed

- **A limit on requests in flight is no longer told as a rate that changed** when the client itself starves
  for CPU. It counted too few requests in flight for a while, and the limit's own refusals read as
  below it, and the remedy was a rate limit (2 of 442 runs on overloaded Linux CPUs, and both runs of
  15's tests on macOS CI). 220 runs of a limit that does change read as before.
- **A run that repeats a proven gain is less often called short of the proof.** One run was given less
  room than the proof's own interval: a p99 66.5 % lower was short of a proof of 66.7 to 77.5 %, and
  its case `not_holding`. The room now holds both what is unsure of the proof and what one run varies by.
- **A stop is heard in the application's own time.** The replay of a unit of work waited out every
  recorded pause before a read and after the last one, so a stopped run stayed open for as long as the
  recording said, and a proof's trial could outlast the 30 s that its units have at most to end.
- **A replay's arrivals add up.** The reads of a unit that start after the window closed are in none of
  its totals, but the intended operations counted them.
- **A hot key's limit is not read as its prefix's.** A limit per key could be reported on the key's
  prefix with the rates of its hot keys summed (80/s for a limit of 40/s, in 1 of 146 runs of
  `lab://hotkey`). Throttling that concentrates on one key of a prefix now counts against a limit per
  prefix.
- **`tail_stragglers` counts only requests that wait for the first byte, and doubts what the client
  made.** Requests stuck in their body (`hung_requests`) were counted with them, and requests that a
  pause of the client itself had delayed were a high-confidence finding. A wait that the client's
  recorded pauses could make is now low confidence.
- **`lab://bandwidth` answers after 5 to 50 ms, not always 5 ms.** A short pause of the client set its
  streams in step, where they stayed, and a run could miss `bandwidth_cap`.

## v15.0.0 — 2026-12-25

From a request to a unit of work. An application that wraps what somebody waits for in
`oprobe_trace::label` gets its profile, its before-and-after and its proofs by that unit. No command,
page or flag is new, and an application without labels sees what it saw in 14.0. The design is
`docs/design/v15.md`. Files of 14.x open unchanged. oprobe-trace is 1.4.0.

### Not shown yet

- No team outside this project has run it on its own workload, and no cloud service was measured.
  The accuracy below is that of an example application on the lab.
- `oprobe-trace` is not on crates.io.

### Added

- **Units of work.** Each call of `oprobe_trace::label` is one unit: its p50 and p99, operations,
  requests, operations that ran one after another, and the share of its time with the storage
  (`units` in the report, `show`, the app). `oprobe_trace::same_label` keeps the label on a task the
  application spawns; ranges OpenDAL reads concurrently count in the unit by themselves.
- **`serial_reads`**: reads of a unit that were sent only after another read had ended, with the
  order of the operations in one unit drawn. They may be able to run at once; the trace shows the
  order, not the reason, and says so.
- **Before and after, by unit.** Two traces with enough labelled work are compared on how long a
  unit takes. 14.0 called a scan that became 60 % faster by sending its reads at once "not
  comparable".
- **A replay that keeps the order.** Inside a unit, an operation starts when the one it followed has
  ended, so a faster request makes the unit faster; the replay is checked, and a remedy proved, on the
  units. On the example application, replayed units took within 4 % of the recorded time at p50, and a
  proof predicted −72.9 % p99 where the changed application measured −70.2 %.
- **`Config::declare`** says how the operator is built (`layers.*`, `read.*`, `write.*`), and a replay
  on a URL starts from it. Without it, oprobe warns that it starts from OpenDAL's defaults.

### Removed

- **Packages for Intel Macs.** The macOS archives, `.pkg` and `.dmg` are for Apple silicon only
  (`macos-arm64`, `aarch64-apple-darwin`; there is no `universal` file any more). On an Intel Mac
  `install.sh` says so; 14.0.0 can still be installed there, and later versions built from source.

### Fixed

- **`lab://bandwidth` shares its cap after a short stall.** The stream that woke first sent its whole
  body on the credit the stall had left, so the bodies followed each other and a run could miss
  `bandwidth_cap`. The streams now take turns.
- `repeated_reads` found in a trace is no longer lost in its replay.
- `oprobe prove FILE.oprobe` said that a file was no run while asking for a run's file; it now says that a
  production trace has to be replayed first.

## v14.0.0 — 2026-12-24

From one remedy to the whole operator, and from numbers to what explains them. `oprobe prove RUN`
tries every remedy, keeps what helps, and proves the final operator against the original one; a
profile shows where time went over the run, across the latency bands, and against the load. No
command, page or flag is new. The design is `docs/design/v14.md`. Files of 13.x open unchanged;
oprobe-trace stays 1.3.0.

### Not shown yet

- No team outside this project has run it on its own workload, and no cloud service was measured.
  The accuracy of the new charts is tested on labs whose faults are known.
- `oprobe-trace` is not on crates.io.

### Added

- **The whole operator.** `oprobe prove RUN`, `run --prove` and the app's **Prove** try each
  finding's remedy, main cause first, on top of the ones kept so far; profile the changed operator
  again; try a dropped change once more after another was kept; and end with a **total proof** in new
  interleaved pairs. The final operator is better only when goodput or p99 is and the other is no
  worse. Each step says why it was kept or dropped and which stage's time moved. One diff holds it
  all. Stopped midway, it reports only what was proven. With neither metric changed, a simulated
  total proof claims a gain in fewer than 5 % of cases, and a test fails above that.
- **Charts that explain a run**, for runs and production traces, in `show --detail`, the JSON
  (`insight` in `show`) and the app: operations in each stage over time, the stages of each latency
  band, throughput and TTFB against the requests in flight with the knee, wait and transfer by
  request size, and the connections as lanes.
- **Charts that explain a proof**: the time of each stage before and after with its interval, goodput
  and p99 step by step, and in the sizing sweep the other metric and the requests per operation.
- **Metrics**: what each layer of the operator did in the run; operations that succeeded at the first
  attempt, wasted requests and bytes, CPU per GiB; requests in flight against the fitted ceiling, and
  the share of the time the slowest 1 % take.

### Changed

- `oprobe prove RUN` without a finding proved the main cause's remedy only. For that, name it:
  `oprobe prove RUN FINDING`. A run with several findings names `oprobe prove RUN` as its next step.
- A point read from fewer than 10 rows is marked, and what was not observed is absent, never 0.
- `nsh` is 0.10.1, `jsonschema` 0.66, and the release workflow's
  actions are current.

### Fixed

- **Trials undercounted goodput by about half an operation per worker.** Each trial's window began
  with idle workers, so a remedy that makes operations queue looked up to 5 % slower than it is. A
  trial's load now starts before its window and what ends in the window counts. In the labs the noise
  between pairs fell from about ±30 % to ±1 % with slow operations.
- `docs/embedding.md` said that `prove` refuses every trace; a recorded workload can be replayed and
  proved since 12.0.
- The app dropped the plan of a run repeated on a real target when a form field reported its value
  late, and Run stayed disabled.
- Two nightly failures: a test read the store before the app had finished its cleanup, and
  `far_apart_small_ranges_are_coalesced` was undecided from the trial noise above.

## v13.0.0 — 2026-12-23

The loop now ends where it began: in production. After a proven change is deployed, two traces
say whether things got better. No command, page, chart or finding is new. The design is
`docs/design/v13.md`. Files of 12.x open unchanged; oprobe-trace is 1.3.0.

### Not shown yet

- No team outside this project has run it on its own workload, and no cloud service was measured.
- `oprobe-trace` is not on crates.io.

### Added

- **Did production get better?** `oprobe show BEFORE.oprobe AFTER.oprobe` (and Compare in the app)
  answers *improved*, *unchanged*, *worse* or *not comparable*, with the change of p50 and p99,
  their intervals, and why traces cannot be compared (`comparison.change`). Like operations are
  compared at one common mix. It is an observation and says so. On simulated traces whose truth
  is known, a test fails above 5 % of false answers.
- **The case follows by itself.** When a proved run replayed the earlier trace, the answer is kept
  on its case: *improved in production*, or *not holding* with the next step. A verified replay's
  next step is to deploy and compare.
- **OpenDAL 0.58 and 0.59** in oprobe-trace, beside 0.60 (features `opendal-0-58`,
  `opendal-0-59`, `opendal-0-60`, exactly one). CI runs the same tests on all three.
- **Labels.** `oprobe_trace::label("compaction", future)` names what the application was doing;
  `oprobe show FILE --by label` splits the storage time by it.
- **Client stalls.** Runs, trials and traces record when the process itself stood still for 100 ms
  or more (`self.client_stalled_ms`, a warning above 1 % of the window, the timeline), as do
  `Exporter::on_client_stall` and the OpenTelemetry histogram `oprobe.client.stall.duration`.

### Changed

- **A trial whose client stood still is measured again**, by one rule for every arm of a prove, and
  the prove's notes say how many.
- **"Short of the proof" needs more than one run's variation.** A verifying run whose client
  stalled, or that fell short by less than the prove's own pairs (or its noise floor) vary, is
  `unclear`: it says to
  run it again and leaves the case as it is. A baseline run whose client stalled is replaced by the
  prove's own baseline trials.
- The app's *Observe a Production Trace…* is gone (with `App::observe`): the comparison replaces
  it. Cases it marked stay as they were.
- A clean replay no longer suggests a run at a higher load: its load is the recording's.
- JSON output and the command line are stable across 13.x.

### Fixed

- A limit on requests in flight read too low when all its throttles came from a wave or two of
  requests (issue #68: 13 to 21 instead of 24 on macOS runners). The throttles of one wave are one
  event, seen in an order that is not the server's: they no longer count as dozens, and the range
  is as wide as that evidence.

## v12.0.0 — 2026-12-22

A proof on your own workload, and a measured answer to "how often is it wrong". No finding,
command or chart is new. The design is `docs/design/v12.md`. Files of 11.x open unchanged;
oprobe-trace 1.2.0 adds one setting and one optional part of the file.

### Not shown yet

The plan for 12.0 set goals that a release cannot meet by itself. They are open, not met:

- No team outside this project has run it on its own workload.
- The accuracy numbers are from the lab and MinIO. No cloud service (S3, GCS, Azure, R2, OSS)
  was measured; `docs/accuracy.md` has the command that measures yours.
- The nightly CI has not been green for 14 days. One symptom of issue #68, a ceiling read at 13
  to 21 instead of 24 on macOS runners, is not explained.
- `oprobe-trace` is not on crates.io.

### Added

- **Replay a production workload.** `Config::record_workload(max_ops)` of oprobe-trace (off by
  default) records what the application asked for: order, times, verbs, sizes and ranges, its
  objects numbered, no keys. `oprobe run OPERATOR --replay FILE` issues it again on generated
  objects, and the report's `replay` says whether operations, requests, p50 and p99 came within
  10 % of the recording. `oprobe prove` proves on such a run, judged on p99, and refuses one that
  did not match. `prove FILE` on a trace prints the replay command.
- **Accuracy, measured** (`docs/accuracy.md`): workloads whose cause is known, on the lab with a
  quiet and a busy client, and on any service through `OPROBE_ACCURACY_TARGET`. CI fails above 5 %
  of wrong high-confidence findings.
- `report.recorded_workload`: whether a trace holds a workload, its operations and length.

### Changed

- JSON output and the command line are stable across 12.x: fields and flags are added, never
  removed or given another meaning. Run, prove, report and trace files are read by the major that
  wrote them and by the next one (`docs/releasing.md`).
- A timeline's last interval no longer counts what operations did after the window in its rates:
  that is in the new `timeline[].drain`, and on a line of its own in `show --detail`.

### Fixed

**Analysis**

- **A cap on requests in flight is no longer told as another limit with high confidence** (issue
  #68). A client that reads its responses late blurs what it sees above a cap's ceiling, and a
  limit per key or a rate that changes fitted the blur better: 11 of 40 simulated runs of a cap
  were a limit per key, with high confidence. A cap rejects nothing well below its ceiling; that
  signature now decides, and the evidence names the other model and the run that tells them apart.
- `key_limit` charges the choice of the hottest key against its evidence: the most throttled of
  many keys exceeds its share by chance.

- `hung_requests` finds hung large uploads when they are alone, or as many as the healthy ones.
- `repeated_reads` recognises whole reads of objects smaller than the nominal size.
- `metadata_cost` no longer advises the service's own list page on OSS and B2 (100 keys), nor on
  a service whose default is unknown.
- The hot-key table keeps its hottest half when it is full; keys used equally often emptied it.
- A timeline interval's p50 to p99.9 include operations that outlived it by many intervals.

**Runs and files**

- Listing runs could delete the file of a slow run still in progress, losing the run.
- When a later operator of `run A B` cannot run, the finished runs are printed, then the error.
- Verification that reaches a byte or duration budget no longer makes a whole run partial, and
  later operators are no longer skipped silently.
- Saving a trace no longer reserves several times the size of its file, and `save_and_reset` no
  longer reports an error after the file was written (a directory that cannot be read).
- A TOML type error never prints the value it refused, which could be a secret.
- A report `.json` that is not UTF-8 is a usage error with a hint.

**Output**

- 99.6 % reads `99.6%`, never `99.9%` or `100%`; a byte short of 1 MiB reads `1.0 MiB`; tables
  align beside emoji.

**oprobe-trace**

- Upload send time and retransmits are attributed after many short-lived connections, and on
  Linux with up to 256 open ones.
- A proxy set only in the operating system is no longer recorded as a direct dial (no test: it
  needs macOS or Windows).

**Lab and CI**

- UploadPartCopy answers 501 and its body is bounded; a paused reader gets no burst above the
  per-stream bandwidth cap.
- A push to main no longer cancels the nightly.

## v11.2.0 — 2026-12-21

The review is `docs/design/v11.1-review.md`; every item in it is fixed here, each with a test.
11.2 is additive: no format, schema or CLI removals. Run files, proves and traces of 11.1 open
unchanged. oprobe-trace 1.1.1 (no API change).

### Added

- `compare` JSON (`CompareRow`): `failed_ops_per_s`, `retries_per_s` and
  `throttled_responses_per_s`, so runs of different lengths compare rates; the app's Compare
  reads them from core instead of computing its own.

### Changed

- The fit, the findings and the diagnosis read one client CPU: the probe's, over the
  measurement window and the cores in use.
- `RunSet.error` (`run -o json`) also carries a failed `--prove`'s error.
- Stored runs keep the `client_saturated` they were built with; run the target again for the
  11.1 rule.
- `docs/privacy.md` says a key's hash is unsalted: a guessed key can be confirmed.
- Release workflow: a read-only token by default; only `publish` writes; checkouts that push
  nothing keep no credentials; the crates.io token is scoped to the publish step.
- CI runs the app's headless suite on Windows for pull requests.

### Fixed

**Analysis**

- **A scheduling lag alone no longer makes the capacity fit client-bound** (A1). 11.1's
  lag-only saturation still selected `ClientBound` in the fit, hiding the queueing and
  bandwidth findings it was meant to sit under; the 11.1 tests fitted with default inputs and
  missed it.
- `client_bound` is High only for a lag well past the run's own limit, not a fixed 20 ms.
- `metadata_cost` names `list.limit` only when it is below the service's own page (1000, or
  Azure's 5000).
- A large upload is judged by its send and first-byte wait together: a slow single PUT is
  found, and one that moved at the others' rate is not hung.
- `tail_stragglers` and the tail-cut and cache replays leave out the warm-up and weigh sampled
  rows; a range read at another offset of a large object is no longer a cache hit.
- The queue wait, the TTFB growth and the queueing chart read the levels the fit reads.

**Prove and run**

- **The prove's shared dataset is deleted with the credentials the trials used**, not the
  stored spec's `<redacted>` ones (E1): with a key in `config.toml` or `--set`, 11.1 got a 403
  and left the dataset billed.
- Trials after the first are no longer charged the shared dataset's upload against
  `--max-requests`.
- A verification read the budget cannot afford leaves the write unverified instead of marking
  a whole run partial (exit 4).
- A request after the duration budget is refused; the up-front duration check covers every
  operator, and a later operator keeps its layer's warm-up.
- A prove trial's warm-up never writes the window's keys, so a dropped warm-up PUT can no
  longer make a write read as corrupted.
- An inconclusive prove never suggests a `--trial` longer than the window allows.
- `run -o json --prove` keeps the runs' document when the proof fails.

**Operator, store and CLI**

- **TOML parse errors no longer print the offending line** (S1): a secret (unquoted, or a
  number) never reaches stderr or `-o json`.
- The TOML diff names a secret option in a comment instead of writing `<redacted>` as its value.
- `--set options.KEY=none` (or `unset`) removes the option, as documented.
- Every saved run reserves its id: two processes that mint one id no longer write one run file,
  and no run file or prove is replaced.
- `show --list` sweeps run files and temporaries left by crashed runs, a day on.
- An empty run reference names no run (`show --rm ""` deleted the only one); labels such as
  `last-good` resolve.
- Deleting a run no longer unlinks a held case lock, and saves to `config.toml` are locked.
- A damaged report `.json` is `usage.invalid_argument` with the damaged-file hint.
- `OPROBE_OUTPUT=JSON` and `--color NEVER` are accepted; the bare app honours
  `[defaults] color`.

**Report and app**

- The timeline's last interval keeps its own events whole when the drain is folded in (R1): no
  more fake cliff (98 requests in 0.98 s showed 36 req/s), and a lone failure no longer rounds
  to 0.
- Opening a `.prove.json` in the app no longer freezes it: the file is read once off the UI
  thread, and the A/B tails read only each trial's report (U1).
- The app's Setup shows the run's start in local time, and the 12-hour marker follows the
  language (`上午`/`下午`).
- CLI tables, wrapping and the forest chart measure terminal columns: CJK keys and emoji align.
- Rounding picks the unit after rounding (`1.00k`, `1.00 s`), and no share below 100 % prints
  as `100%`.

**oprobe-trace 1.1.1**

- **A long-lived writer or hung request no longer costs ~90 MiB** (T1): open intervals keep
  2-digit histograms (~13 KiB, exact max), at most 64 open; an operation live across
  `save_and_reset` no longer holds the new window's intervals. A save is sized from estimates,
  not an extra snapshot and a second serialisation of every row.
- An upload no longer reads the kernel statistics of every remembered connection; closed ones
  are forgotten.
- Proxied dials are attributed as reqwest routes them (`NO_PROXY`, `https://` and `socks5://`
  proxies), with no blocking lookup in `layer()`; a CONNECT or SOCKS handshake is proxy time,
  not TCP.
- A trace whose latency histogram vectors disagree is refused instead of panicking the reader.
- Hot keys that become hot after the first 8192 are reported, and reads past 2 M keys are still
  told cold or warm.
- A save syncs its directory after the rename.

**Lab**

- **The lab bounds every request body** (L1): control and copy bodies are capped at 4 MiB, and
  a faulted request's body is drained, not kept.
- **A cancelled upload no longer overwrites an object** (L2): 400 IncompleteBody, nothing
  stored.
- A malformed or reversed `Range` is ignored (200, as S3 does), and bandwidth caps no longer
  drift below their rate.
- `accept()` errors back off, silent TLS handshakes time out, and per-key rate buckets and open
  multipart uploads are bounded.
- The per-key limit takes its token when the global limit throttles, and a reset never takes an
  error's request.

## v11.1.0 — 2026-12-16

The plan is `docs/design/v11.1-plan.md`. 11.1 is additive: no format, schema or CLI removals.
Run files, proves and traces of 11.0 open unchanged.

### Added

- **oprobe-trace 1.1.0: field accessors on `ReqRow` and `OpRow`** (one getter per field). The
  workbench reads rows through them, a first step towards rows in columns in memory (D9);
  the fields themselves are unchanged.
- **The app follows the system's accent colour** (nsh 0.10): the selection, the focus ring and
  the default button take the colour chosen in the system's settings, and the theme's primary
  where the system names none (the terminal).
- **A Dock menu on macOS** with New Run… and Stop.
- **Marks on a request's waterfall bar**: where the upload was acknowledged, where the service's
  own time began (`Server-Timing`), and where the wait it asked for (`Retry-After`) ends.

### Changed

- **Saturation is relative to the run's requests** (`docs/design/v11.1-plan.md` §2). The
  client counts as saturated (`report.self.client_saturated`) when its CPU is at 90 % of the
  cores in use, or when its scheduling-lag p99 passes a tenth of the run's median request and
  5 ms. 11.0 counted any lag over 5 ms, the noise floor of a busy machine: `client_bound` led
  `lab://clean`, the demo and `lab://uplink` at 8–31 % CPU. On 3 cores with CPU hogs, uplink's
  parts (260 ms) and `lab://queueing -c 64` (160 ms) lagged 4–9 ms and are no longer
  saturated; `lab://clean` (2–3 ms requests at 7–13 ms of lag) still is, and says so.
- **One rule beside a saturated client.** Counts stand (failures, throttled responses,
  pages per listing, reused connections, re-read bytes, operations that timed out); a finding
  that reads timing stands when its delay dwarfs the lag: twice it for a typical request, ten
  times for one request's extreme. The per-code exceptions are gone.
- **A lag with the CPU idle is a caveat** (U4, C8, U8): `client_bound` from the lag alone
  ranks under the other findings at `info` (it leads only alone), says the lag and the limit it
  passed, and its remedy names no hardware ("rerun on a quieter machine"). `client_bound` has no
  `next`: its numbers are on the page that shows it.
- **nsh 0.10.** Among its fixes: the menu shortcuts and F11 work in app windows on Linux.
- **Run times in the sidebar read in the viewer's time zone**, as the system writes a short date
  and in its 12- or 24-hour time. 11.0 showed the stored UTC time (8 hours off in UTC+8).
- **CI warns early.** The macOS lab shards run on every pull request into `main`. The lab
  tests are split by hand into three balanced shards (`.github/scripts/lab-shards.sh`, checked
  so that every lab test is in exactly one), and the per-lab default-workload test is one test
  per lab (`default_workload_shows_its_fault::NAME`). The nightly runs every lab test five
  times and opens or updates a `ci-nightly` issue when anything failed. The release builds
  start at once; only publishing waits for CI.
- `docs/releasing.md` states the MSRV policy: oprobe-trace 1.95 (OpenDAL's), the workbench 1.97.

### Fixed

- An open loop that fell behind with the client idle no longer drops findings: `lab://listing
  --rate 100` keeps `metadata_cost`, and it leads (C1).
- The queueing form of `throttling` is not switched off by a scheduler lag it dwarfs (U5).
- The single-PUT form of `slow_multipart` carries its request time (`put_ms_mean`) and stands
  beside a lagging client (C2).
- `hung_requests` no longer calls uploads hung that move at the large uploads' usual rate
  (C3); raised by timeouts alone, it says so instead of "0 requests … the slowest 0.00ms", and
  it stands beside a saturated client (C4).
- `metadata_cost` (a stat before each read) measures the HEAD's share of the operations'
  service time, not of an open loop's queue (C5).
- `prove`'s throttle and error gates turn only a gain into `inconclusive`; a proven `worse`
  stays worse, with the note (C6).
- oprobe-trace reads an HTTP-date `Retry-After` against the response's `Date`, not the local
  clock (C7).
- The download `bandwidth_cap` evidence prints the fitted cap, not the run's read + write
  rate (C9).
- Ranges fetched one after another say "fetch each read's ranges concurrently", not "split each
  large read" (C10).
- The `rate_limit` prove starts from the time a request of the measured window holds the
  service, without the warm-up (C11).
- **`lab://timevarying` is no longer read as an in-flight limit.** The lab's stepping rate now
  counts from the first measured request: the run marks every request outside the measured
  window (probes, the dataset's upload, the warmup) on a local endpoint, and those no longer
  start the clock. The drop from 600 to 150 requests/s falls 1.5 s into every run's window,
  where it fell anywhere from 0.5 to 1 s in before.
- **An in-flight limit must hold on both sides of a change point.** A step that throttles
  arrivals at or below its ceiling on one side of a better-fitting change point is refuted
  (it was guarded only when it absorbed a rate fit, and won outright by 7 BIC on Windows CI);
  and a change whose two sides carry loads more than 2× apart at their service times no
  longer restates a cap.
- A run of a proven `layers.tail_cut` is verified against its proof: the 2 s warm-up the layer
  forces is no longer a workload of its own, so `demo` → `prove` → the saved operator → "verified:
  matches the proof" now ends for the demo's own remedy (U1).
- A verified run proves nothing again: a finding whose remedy the proven change makes says
  `applied in this run (…): what is left is the service's` and has no `next`, in `run` and in
  `show`; `show` of a verifying run prints (and `-o json` carries) its `verified` too (U2).
- Text `prove` ends with `next:` (the changed operator on the run's workload, as the JSON's
  `next[0]`) and, for an improvement not saved, `save:` (the same proof with `--save op.toml`,
  also a JSON `next` step) (U3).
- A proved or saved run's `next` is the run that verifies it, not the same prove again; a
  verified one's is the two runs side by side (U13).
- An inconclusive proof at its most pairs names the trial length that would decide it and runs
  it as `next` (`--trial`), or says the effect is below the noise here (U7).
- `show --by stage` has a `retry backoff` row, and its shares are of the requests' time and the
  backoff together, as "where the time goes" is (U6).
- `prove --help`, `run --prove` and the README say which finding is proved by default: the first
  with a remedy, the one the run's `next` names (U9).
- A lab run of its own workload is labelled by it (`read, 8 × 4.0 MiB`), not by the preset it
  starts from (U10).
- The README's `small_ranges` row names its second form, a large read in one stream (U11).
- `show --list` with no runs suggests `oprobe demo` only (U12); a long change is cut in its
  paths, never its values, and the footer reads "N prove trials hidden" (U15).
- The progress line leaves out a column that does not fit instead of cutting a number, and
  writes no colour code under `--color never` (U14).
- A profile no longer prints the replayed p99 of a remedy (`run` never prints a size); the JSON
  keeps `replayed_p99_ms`, documented as an estimate (U16).
- The app's case line names the finding whose remedy is to prove (U17).

## v11.0.0 — 2026-12-13

The plan is `docs/design/v11-plan.md`, all of it in one release. 11.0 opens the runs, proves
and traces of 10.x.

### Upgrading from 10.x

| 10.x | 11.0 |
|---|---|
| `oprobe.run/10`, `oprobe.report/10`, `oprobe.prove/10`, `oprobe.trace/10` | `/11` (10.x files still open) |
| schema `$id` `…/schemas/9/<name>.json` | `…/v11.0.0/schemas/<name>.json` |
| `--set concurrency=…` (and `duration`, `objects`, `object_size`, `rate`, `seed`, `preset`, `existing`) | the flag (`--concurrency …`) |
| `--set retries=…`, `tail_cut`, `max_inflight`, `io_concurrency`, `cache`, `endpoint`, … | the operator path (`layers.retry.max_times`, …; the hint names it) |
| `report.capacity.source`, `capacity.calibration_bias_ratio` | gone |
| `schemas/events.json`, `oprobe.events` | gone (no command printed events) |
| oprobe-trace 10.x, versioned with oprobe | oprobe-trace 1.0.0, its own version line |
| `oprobe_trace::{Summary, ApiStats, VerbStats, RetryLinking, DimensionStats, …}` | reached through `Snapshot`'s fields, not named |
| `oprobe_trace::EffectiveKnobs`, `Snapshot::effective_knobs` | gone (the report's `effective_write` is unchanged) |


### Added

- **A prove as a forest plot.** Prove's result shows every metric as a row: its change with a
  95 % interval, no change ruled and the noise floor shaded, the objective first. The CLI prints
  the same rows as `├──●──┤`, each on its own sequential interval (`SecondaryMetric.change`).
- **Every finding shows its evidence.** Queueing: the time to first byte at each in-flight level
  with the fitted queue. A limit that moved: its change points and each segment's rate, on the
  evidence and on the timeline's requests and problems charts. A bandwidth cap: the capped
  direction against the cap. Cold connections: new connections per second with the dial p99.
  Client-bound: the CPU. Metadata cost and slow multipart: each API's slowest requests by stage.
  Dots weigh by their requests.
- **Waterfall detail.** A request's connect stage is split into DNS, TCP, proxy and TLS, and the
  waterfall has a time axis.
- **Compare by stage.** Compare draws each run's change per operation by stage as diverging bars.
- **Did it get what prove promised?** A verified or observed case draws the prove's interval
  against what the verifying run and production observed.
- **Whose tail is it?** The whole run's tail plot overlays each verb's tail, and an open-loop
  run shades where arrivals that never started make the tail a lower bound.

### Changed

- **Formats `/11`, and 10.x files still open.** Runs are `oprobe.run/11`, reports
  `oprobe.report/11`, prove results `oprobe.prove/11` and traces `oprobe.trace/11`. 11.0 reads its
  own and 10.x's `/10` files (they read as this version's; the fields 11.0 dropped are ignored),
  and refuses older ones with a hint. A consumer that checks the schema string accepts `/11`.
- **Schema `$id`s resolve.** Each is its checked-in file at the version's tag
  (`https://raw.githubusercontent.com/hxddh/oprobe/v<version>/schemas/<name>.json`); 10.x used
  `…/schemas/9/`, a path that never existed.

- **A setting has one spelling.** `--set` refuses the workload keys that have a flag
  (`concurrency`, `duration`, `objects`, `object_size`, `rate`, `seed`, `preset`, `existing`) and
  the 5.x short names of operator paths (`retries`, `tail_cut`, `max_inflight`, `io_concurrency`,
  `cache`, `endpoint`, …), each with a hint naming the flag or the path. A trace's reproduction
  command passes `--objects` as a flag.

- **The app paints a run from its report, and the rows fill in behind.** A run file ends with
  an index to its report (a zstd skippable frame, so 10.x readers and files are unaffected): the
  report reads in under a millisecond, and the Profile shows the lead, the numbers, the findings
  and the timeline at once; ranges, the waterfall and the heatmap's cells follow when the rows
  are read. A selected range is recomputed off the UI thread (a drag that moves on ends the
  stale computation), and weights and keys are looked up by operation id without SipHash: a
  tenth of a 637k-operation run takes 128 ms instead of 174 ms, all of it 0.97 s instead of
  1.57 s.

- **Opening a run is about three times faster.** Segments are parsed and their rows built on
  several threads while the file decompresses, and rows are put in time order by sorting their
  keys and moving each row once. A 1.27 M-row run file reads in 0.53 s instead of 1.51 s
  (4 cores).

- **The sidebar makes only the rows in view.** The run history is a virtualized list: 200 runs
  make the rows that show (under 60 instead of 200), and ↑/↓, Home/End and type-select scroll a
  run out of view into it. The history is re-read off the UI thread when the store changes on
  disk, and a list that comes back the same costs the window no work.

- **A big run holds about half the memory on Linux.** What a run's decode and its views free
  is given back to the system (glibc kept it in per-thread arenas): a 637k-operation run open in
  the app holds 429 MiB instead of 787 MiB, and 133 MiB instead of 483 MiB once closed.

- **A run opened again shows at once.** The app keeps the last four runs it opened (2 M rows
  at most) and shows one again without reading its file, while it is unchanged on disk; only
  its proves and case are read again; Compare uses the same runs. A key held down in the
  sidebar selects as it goes and shows the run it rests on (100 ms), without reading every run
  it passes. Opening a run reads the store's proves once, not twice, and each prove file is
  parsed once per version.
- **A range is faster.** Each operation's weight is looked up once, hot keys hash with
  foldhash, and the tail split selects the slowest 1 % instead of sorting every operation: a
  tenth of a 637k-operation run takes 74 ms instead of 114, the whole run 525 instead of 680.

- **Charts that misled.** Terminal heatmap cells fill at least half a cell and shade by
  lightness, not transparency. A p99 or p99.9 with too few operations per interval is drawn
  over merged intervals ("p99 per 2 s") instead of as dots. Throttled and failed intervals are a
  hatched strip under the plot, not full-height bands. Compare's runs differ by dash pattern
  too. The palette reads apart under deuteranopia and every series colour is at least 3:1 on
  its background. Every chart's accessibility summary states its fact (the limit, the p99, the
  interval), not only its axes.
- **Throughput against concurrency.** What was served at each in-flight level weighs by the
  time the run held it, and a numeric sizing sweep is drawn on the value's own axis (the axis
  of concurrency) instead of in the order tried.
- **The app tells you when a job ends, and the notification opens it.** The first run or prove
  asks the system for leave to notify (on macOS notifications never showed: nothing asked). A
  job that ends while the window is in the background notifies, badges the app's icon with the
  jobs that ended unseen (cleared when the window comes back) and opens its run when clicked.

- **A slow read keeps the page.** A run or comparison that takes longer than 150 ms to read
  dims the page you were on and shows a progress indicator, on Profile, Operator and Compare
  alike; Profile and Compare no longer blank, and Operator no longer shows the old run with no
  sign.

- **Screen readers hear the app.** The sidebar reads the row under the cursor as ↑/↓ move it;
  the operators' names and the sections are headings with a level, the toolbar is a toolbar,
  the comparison and the per-operation numbers are tables, and meters and the job's status are
  progress bars.

- **The keyboard reaches everything and comes back.** Shift+F10 and the Menu key open a run's
  menu; F10 opens the main menu and F1 the documentation in the window on Windows and Linux;
  type-select takes any character; the keyboard returns to the run list after a menu, an alert or
  a dialog closes.

- **The window's title names the run** and its operator (or the runs compared), and the app
  restores the run selected last and, on Linux, the window's size and whether it was maximized.

- **A delete selects the run beside it and undoes with mod+Z** (Edit ▸ Undo Delete).

- **macOS menus are the system's.** Window is the system's Window menu (File was taken for it),
  File ▸ Close Window is ⌘W, View ▸ Enter / Exit Full Screen follows the window, and sidebar rows
  and buttons do not light up under the pointer.

- **Dialogs dim the window with black** (none on macOS); dark mode used to lighten it.

- **New Run names workloads** (Small files, Large objects, …), gives Concurrency its own row and
  wraps its labels at a large text size. Push buttons are 32 pt high on Windows and 34 pt on
  Linux, the page inset is 20 pt and spacing is on the 4 pt grid.

- **One set of outlined icons** (Run Again's ▶ was filled), a real chevron on pop-ups and
  disclosures, and symbols in the context menus.

- **Copy.** Percentages have no space before % ("12.3%"); Chinese says 复制 off macOS and 拷贝
  on it, and Operator one way; a hint names only this platform's modifier key; "Running"; the
  empty Profile no longer names a Runs page that is gone. Chart labels write percentages the
  same way.
- **Every lab is documented, and each finds its fault.** `docs/cli.md` and `oprobe lab --help`
  list all 18 scenarios with their faults, default workload and finding (12 were hidden), and an
  unknown scenario's hint names them all. `lab://lossy` now reads 8 × 4 MiB objects whole and
  finds `small_ranges`; `lab://dial` runs with `http.keep_alive = false` and finds
  `cold_connections`; `lab://listing` lists with `list.limit = 16` and finds `metadata_cost`
  (each found nothing before). These operator values apply to the bare `lab://` URL only.
- **The trace compatibility promise says one thing.** oprobe reads the trace files of its own
  major and of the one before: 11.0 opens `oprobe.trace/10` files, tested against a checked-in
  trace written by oprobe-trace 10.1 (`docs/embedding.md` said a file was read only by the
  version that wrote it).

### Removed

- **Dead report fields:** `capacity.source` (only ever `this_run`; `tune` and `history` were
  never built) and `capacity.calibration_bias_ratio` (never set). The 4.x fallbacks that rebuilt
  hypotheses from the ceiling, and the throttled-seconds rate that `reconcile` always
  overwrote, are gone with them.
- **`schemas/events.json` and the `oprobe.events` format.** No command prints events; they are
  the in-process bus the app draws from, and the schema described a stream that did not exist.
- **Breaking (oprobe-trace): a smaller public API before its first publish.** The crate root
  names `layer`, `Config`, `Handle`, `TraceLayer`, `Exporter` and its record types, and
  `Snapshot`; the ~30 types of a snapshot's parts (`Summary`, `ApiStats`, `VerbStats`,
  `RetryLinking`, `DimensionStats`, …) are reached through `Snapshot`'s fields and are no
  longer named or promised. `EffectiveKnobs` and `Snapshot::effective_knobs` left the crate:
  what OpenDAL did with the run's write chunk is oprobe's own (the report's `effective_write`,
  unchanged), and trace files no longer carry it. The lab's TLS acceptor moved from
  oprobe-trace's `__internal` into oprobe's lab, and oprobe-trace no longer depends on
  `tokio-rustls`.
- **oprobe-trace has its own version line: 1.0.0.** It followed oprobe's version through 10.x
  (and was never published); from 1.0 its semver tracks its own API, and its first crates.io
  release is `oprobe-trace = "1"`. A trace file still names its format (`oprobe.trace/11`); a
  trace's profile now says what wrote it (`oprobe-trace 1.0.0 · run …`), not "oprobe 1.0.0".

### Fixed

- **Secondary text on the macOS selection reads.** It was white at 70 % on the accent (3.3:1);
  it is now at full strength (5.2:1 light, 4.7:1 dark).

- **Dropped files.** A file promised by the source (a mail attachment) opens, kept under
  `<data>/received/`; a Windows share (`file://server/share/…`) opens as `\\server\share\…`
  instead of a relative path.

- **The proof a run offers is its first finding worth one.** `run --prove` and the run's
  `next` keep the finding rank and put low-confidence leads last (10.1 proved a
  low-confidence `throttling` on `lab://noisy` before its high-confidence `errors`). An
  inconclusive proof offers the next finding to prove.
- **The trade-off gate holds its error rate.** A secondary metric's interval widens with the
  pairs, as the objective's does (10.1's gate read a trade-off in 7 % of proofs of no change).
  The t quantile past 30 degrees of freedom follows its table.
- **No hello-retry where there was none.** rustls 0.23.49 offers two key shares; the TLS
  stage reads a retry only when the server asked for a group not offered.
- **A local file oprobe may not write is a config error**, with a hint naming
  `OPROBE_DATA_DIR` and `OPROBE_CONFIG`, not a denied storage credential.
- **A report with a value that is not a number reads back** (`null` was written for NaN).
- **A lagging scheduler with CPU to spare says so** (10.1 printed "the client set the pace"
  next to CPU 8 %).
- **Exact percentiles** come from the rows only when at most 0.05 % of the operations lack
  one; otherwise the histogram.
- **`memory` and `fs` refuse `http.*` and `layers.concurrent_limit.http`**: they have no HTTP
  client, so the setting changed nothing. The hint names `layers.concurrent_limit.operations`.
- **S3 Express `CreateSession`** is a control request, not a GET of data.
- **`small_ranges` ignores reads at link speed** (1 GiB/s and more per stream: loopback).
- **The prove ETA** charges a trial that reads the shared dataset its warm-up, window and half
  a second (`lab://throttle`: "1m 25s – 6m 2s" for a proof of 17 s; now "17s – 1m 30s").
- **The heatmap's straggler band shows on a terminal**: cells are opaque, their count a
  lightness, and at least half a text cell.
- **One in-flight kernel.** Capacity and the limit fit share one request interval, ending
  when the response body has arrived (the server holds the request until then), and one
  level kernel whose burst windows grow with the client's measured scheduler lag. The lab
  puts its own in-flight level in each request id (`oprobe-s3-req-000123-at-17`), and the
  tests judge the ceiling against it.
- **A buffered upload is no shared cap.** An upload lasts until the first response byte, when
  the server has read its body; the send alone ends once the body is in the socket buffer,
  and a loaded client read `lab://uplink`'s per-stream limit as `bandwidth_cap`.
- **Large reads are split only when more streams keep their rate.** `small_ranges` no longer
  proposes `read.concurrent` when each stream's rate falls as streams are added (they share a
  link, CPU or disk); with every core busy, `lab://uplink`'s loopback reads drew it.
- **Cleanup deletes only a run's prefix**, never the root or another name; the unused
  `cleanup::sweep` (which deleted any `oprobe-run-*` whose age did not parse) is gone.
- **Case records** are updated under a file lock: the CLI and the app updating one case at
  once lost a change.

- **The app's p50, p99 and p99.9 marks are the table's.** A distribution thinned to 240 points
  read them up to a step above the nearest rank; every thinned distribution (rows, weighted
  ranges, the histogram) now keeps the point that first reaches each reported quantile, through
  one thinning kernel.
- **A stalled machine no longer turns an in-flight cap into a rate limit.** The request-rate
  check that tells a bucket from a cap summed each request's service as the client saw it; a
  stall that delayed a dozen responses doubled the sum, and 4 of 10 `lab://throttle` runs on a
  loaded machine (and macOS CI) read `rate_limit`. Each request now counts up to twice the
  median service; a bucket's burst of ordinary requests is unaffected.
- **Sequential parts stand beside a lagging client by their request time.** `slow_multipart`
  stood when its mean send time dwarfed the client's scheduling lag, but the send ends when the
  socket buffers take the body: `lab://uplink` sends for 34–51 ms of a 250 ms part, and a lag
  of 5.32 ms on macOS CI dropped the finding. It now compares the mean part request
  (`part_ms_mean`, a new evidence value).
- **One in-flight sweep and one ceiling.** The capacity chart's peak and mean come from the
  sweep that gives each arrival its level (an arrival could sit above the reported peak), and
  the chart and the in-flight hypothesis read their ceiling from one kernel: the likeliest
  split, moved past the clean levels just above it. 10.1 charted the split, the hypothesis
  moved it, and `reconcile` widened the bracket to hold both; it no longer widens. The level
  table is built in one pass (the fit scanned every arrival once per level).
- **One quantile rank.** The recorder's histograms, a snapshot's `LatencyHistogram`, the
  report's exact and weighted percentiles and the app's distributions use one nearest-rank
  rule (`q·n` up to float error: 0.07 of 100 is the 7th, which the exact and histogram paths
  read as the 8th). On a sampled run the app's p50–p99.9 marks are the table's values, not
  the upper bound of the 12 % bin that holds them.

### Release and CI

- **A release waits for CI on its commit.** The release workflow's `meta` job waits for CI's run
  on the same commit and stops unless every job passed (`.github/scripts/ci-gate.sh`; CI's own
  release builds excepted). It no longer runs its own Linux-only tests: 10.1.0 published while
  CI failed on its commit.
- **A speed budget in CI**: the headless UI test bounds what opening a run and selecting a range
  cost the window in nsh's work counts (commits, mount items, layouts, text measures).
- **The crates.io job fails without `CARGO_REGISTRY_TOKEN`**, after the GitHub release is out,
  instead of showing green with nothing published.
- **The lab tests run in their own CI job, in three shards**: on Linux for every pull request,
  and on macOS and Windows for main (which a release waits for) and nightly. Serialized, they
  were 783 s of the 898 s test job.
- fake-gcs-server and Azurite are pinned by digest; `deny.toml` ignores no advisory (all five
  entries were no longer encountered); taiki-e/install-action 2.91.0, action-gh-release 3.0.5.
- tokio and hyper-util pin only a version in the workspace, and each member names its features:
  oprobe-trace inherits them instead of keeping private copies. The MSRV stays 1.97.

### Docs

- `docs/design/v11-plan.md`: the plan of 11.0, one release (wrong results to
  fix first, dependencies, charts, the app's speed and native conventions, the major's debt).

## v10.1.0 — 2026-12-10

### Added

- **Drop a bucket's link on the app.** A link dragged out of a browser onto the window (a
  bucket's page in the S3 or GCS console, an `https://BUCKET.s3.amazonaws.com/…` or Azure Blob
  address) opens New Run on its storage URL, planned first; a link that names no bucket opens
  nothing. nsh 0.9 hands a drop's web links to the app.
- **Console links as the OPERATOR.** A bucket's page in the S3 console
  (`https://REGION.console.aws.amazon.com/s3/buckets/BUCKET?prefix=…`) or the GCS console
  (`https://console.cloud.google.com/storage/browser/BUCKET/…`) reads as its `s3://` or `gs://`
  URL, wherever a pasted bucket address does.

### Changed

- **Dependencies.** nsh 0.9 (the app's toolkit: a layout cache, fixes to lists, overlays and
  menus; its clipboard call is now `set_clipboard_text`), windows-sys 0.101 (oprobe-trace now asks for
  `Win32_System_IO` itself, which `WSAIoctl` needs), jsonschema 0.65
  (tests only), and the compatible updates of the lock file (hyper 1.13.1, hyper-util 0.1.22,
  http 1.6, rustls 0.23.48, rcgen 0.14.12, rand 0.10.5).

## v10.0.0 — 2026-12-09

The plan is `docs/design/v10.md`. 10.0 is built on OpenDAL 0.60. It reads no data of 9.x:
stored 9.x runs are viewed with 9.x.

### Changed (breaking)

- **OpenDAL 0.60.** oprobe-trace needs OpenDAL 0.60, Rust 1.95 (OpenDAL 0.60's own minimum) and,
  for `otel`, `opentelemetry` 0.33 (the version OpenDAL 0.60's metrics layer uses).
- **The formats are `/10`:** `oprobe.run/10`, `oprobe.report/10`, `oprobe.prove/10`,
  `oprobe.events/10` and `oprobe.trace/10`. Files of 9.x are refused with a hint. `op.toml`
  stays `oprobe.operator/6`.
- **`layers.cache` is OpenDAL's `CacheLayer`** over the `foyer` service (9.x: the deprecated
  `FoyerLayer`). A read caches the aligned 1 MiB chunks it touches instead of the whole object,
  only objects with an identity (an etag, a version, or a modification time with a length) are
  cached, and cached metadata is trusted for a minute. So small ranges of large objects are now
  a cache to propose: `repeated_reads` no longer turns them into advice, and `prove` refuses a
  cache only when one object read is above its 1 GiB ceiling. The versioned-bucket stale read
  of 9.x's cache is gone. The generated Rust builds `CacheLayer::new(Operator::new(Foyer..))`
  and calls `opendal::install_default()` (the registry and the executor).

- **The SLA is gone.** `verdict.problems` (fixed checks: corrupted data, errors over 1 %, no
  operation, a stalled open loop) replaces `report.sla`, `verdict.sla`, the `sla.*` keys and
  `--fail-on`.
- **Shares are ratios (0–1):** every `*_pct` field is now `*_ratio`; the cost-model leftovers
  (`monthly_usd`) are removed.
- **A prove trial ends at its window.** An operation still in flight at the deadline is cut and
  its latency is censored there (a lower bound), in both arms, instead of the trial waiting for
  it. `summary.censored_ops_count` and `trials[].censored_ops_count` count them; a censored p99
  prints as "≥". The requests a cut operation made still count. The warmup ends at its deadline
  too (draining its retry backoffs took most of a trial's overhead); the measured window then
  waits for the cut writes' aborts and about one service time, so what the cut left at the
  service does not throttle it.
- **`trade_off` verdict:** an improvement whose other performance metric (goodput on a p99
  objective, the p99 on a goodput one) regresses beyond its own interval is a `trade_off`, with a
  note naming the cost. 9.12 called a rate cap "improved on p99 −78 %" while goodput fell 22 %.
  A proof whose objective decides while the other metric still leans worse, undecided, runs on
  until it can tell.

- **`run -o json` prints the brief.** Each run carries `brief` (the target, the verdict, the key
  numbers, every finding with its remedy path and its next step as argv) instead of the whole
  report; `--detail` adds the report (`run --detail` is new; in text it prints the whole profile).
  The report of a stored run is `oprobe show RUN -o json`. The schemas that carry a report
  (`run`, `show`, `events`) refer to `report.json` (`{"$ref": "report.json"}`, against their
  `$id`) instead of embedding it: `schemas/` shrinks from 612 KB to 270 KB.

### Added

- **`layers.aimd`:** OpenDAL 0.60's `AimdLayer`, request rates that follow the service's 429s
  and 503s, with `max_rate`, `min_rate`, `additive_increment` and `burst` (OpenDAL's defaults).
  It is a layer to prove with `--with layers.aimd=on`, for a quota that moves; no finding
  proposes it (see "Evaluated and not taken").
- **The app's case model.** A finding is the unit of work: a run's case goes found → proved →
  saved → verified → observed in production, or not holding. Core derives it from the run's
  findings, its newest prove and a case record (`runs/<id>.case.json`: where `prove --save` or
  the app's Save put the change, the run that verified it, a production trace that observed it).
  The sidebar shows each run's case, Profile a case line with its next step, and `show` (text
  and JSON) and `show --list` carry `case`.

- **Verify in production.** The app's *Observe a Production Trace…* (`App::observe`) marks a
  verified case observed in production by an oprobe-trace file taken after the deploy: the
  trace's objective against the run's, with no interval.

- **`run --prove`: the loop in one command.** The run, then the proof of its first provable
  finding's remedy and the diff: in a terminal one after the other, in JSON one document (the
  run set's new `prove`). The exit code is the proof's. In a terminal, a plain `run` with a
  provable finding asks "prove it now? [Y/n]" after the brief.

- **The loop has an end.** A run of a proven operator, on the proof's workload, says "verified:
  matches the proof" (or how far short it fell) and suggests no further prove; `-o json` gives the
  run's `verified`.

- **Typed output for agents:** a prove's JSON carries its `lead` sentence and the change as
  `settings` (`[{path, value}]`, numbers and booleans typed; until now the value lived only in
  strings of Rust and TOML), and every `next` step carries its `argv`.

### Changed

- **`--dry-run` checks access.** Besides the plan, it sends the requests a run opens with (the
  endpoint and its protocol; list one key; write and delete a 1-byte probe under the run prefix,
  none with `--read-only`) and reports them (`plans[].access`). A target that refuses exits with
  the error the run would fail with. 9.x planned an unreachable endpoint as cheerfully as a good
  one.
- **A first run on real storage has a time budget.** With no budget given (flag or config), the
  first run on a target never measured gets `--max-duration` of twice the plan's ETA, at least a
  minute more, and a warning that says so. A run that hangs or uploads far slower than planned
  stops before it costs much.
- **Plain words first.** A prove leads with one sentence: "Set `layers.concurrent_limit.http = 8`:
  p99 ≥ 252ms → 64.0ms, goodput unchanged, high confidence." The interval, pairs, noise, sizing,
  secondary metrics and notes moved behind the new `prove --detail` (and `show PROVE_ID`). A
  companion setting the operator already has (`layers.retry.jitter` when it is on) is no longer
  part of the change.
- **Ctrl-C keeps what the run is sure of.** An interrupted run with a second or more of its window
  keeps its medium- and high-confidence findings, and `prove` takes it, as a budget-stopped run
  already did. 9.x discarded a 4.8 s run of 4 818 operations as `invalid_run`. A partial run of
  either kind drops its low-confidence leads, which needed the rest of the window. A shorter run,
  or one a fatal error ended, still leads with `invalid_run`.
- **A budget too small is refused upfront**, with the size it needs: a `--max-duration` shorter
  than the warmup and a second of the window, or a dataset whose upload alone would spend
  `--max-requests`. 9.x started the run and saved a partial one too short to judge.
- **One dataset per prove:** the first trial generates it under the prove's own prefix and every
  later trial reads it; the prove deletes it when it ends (a killed prove's is swept by the next
  run against the target).
- **1 s trials, up to 12 pairs:** `prove` defaults to `--trial 1s` and `--pairs 12` (were 2 s and
  6). A trial now costs about its window plus 0.5 s, so the same budget buys twice the pairs, and
  a close call decides instead of ending `inconclusive`.
- **One baseline:** when the run's slowest operations outlived a trial, the prove says why its A
  trials show a shorter tail and fewer errors than the run (a note names the run's p99, its
  longest operation and the errors that came after a trial's window), instead of disagreeing
  silently.
- **Sizing tolerates chance:** a trial is over `--max-throttle` only beyond chance (z > 2), as
  the verdict judges it: 3 throttled answers in 1 300 no longer refuse a cap at the limit.
- **Fit-first sizing:** a fitted in-flight, rate or bandwidth limit is tested with one step above
  it (2 trials) instead of a bracket search (5–6); a fit that proves too high falls back to the
  search.
- **Internals:** one field registry for `--set`, the app's editor and the diff; one stats kernel
  for every quantile; oprobe-core's public surface cut from 1444 to 543 items.

### Fixed

- **`TailCutLayer` acts from its first samples.** OpenDAL 0.59 ignored every latency of the
  layer's first 10 s, and 9.10–9.12 warmed every run and trial with the layer up for 11.5 s past
  that blind start, judged its stragglers only after it and warned about it. 0.60 counts them
  from the start: the warm-up is 2 s (the layer's first 32 samples), and the blind-start model
  is gone from the findings, the simulator and the warnings. A proof of `tail_cut` is about
  10 s shorter per cold trial.
- **A retry's backoff works under oprobe's executor.** oprobe-trace's scope-propagating executor
  forwarded only `execute`: OpenDAL 0.60 asks the executor for timers, and every retry failed
  with "RetryLayer requires an executor with a timer". It forwards `try_execute` and `sleep` now.
- **A coalesced cache read is a miss.** `CacheLayer` fills a chunk on a task carrying the
  reader's scope, and a second reader of that chunk waits for the fill; the waiter read as a
  hit. A fetch in a lookup's own scope now holds its key in flight, as an adopted one did.
- **Errors that follow no load no longer overturn a proof by chance.** The gate that makes a
  verdict inconclusive when the changed operator throttles (or fails) more than the current one
  took a difference beyond z = 2 as the change's doing: on `lab://noisy` (random 503s) the
  baseline's 1.37 % against the candidate's 3.02 % (both average 3 %) overturned an
  `improved` in CI, about one prove in 40. It asks z > 3 now (one in 700).
- **A burst's throttles read at the level the server saw.** Requests started within the same
  fraction of a millisecond (a window's first wave, retries after one backoff) reach the server
  in an order their stamps do not show, and an in-flight limit throttles whichever arrive last.
  Read in the client's order, a throttle stamped early in a burst sat far below the limit (9 and
  12–15 on a lab limited at 24), and the ceiling's bracket closed below it about one run in 20
  (9.x as much as 10.0). A burst's requests now arrive together, the clean before the
  throttled.
- **Compare's baseline for runs of one second.** A run's start is stamped to the second; two
  runs of the same second were compared in the order they were picked, so the baseline could be
  the newer. They now go by id, as the sidebar lists them.
- **Sequential uploads survive a busy client.** On a client whose scheduling lag just crossed
  the saturation threshold (5.35 ms at 15 % CPU on a macOS runner), `slow_multipart` was dropped
  beside `client_bound`, though each part took a quarter second to send. Its evidence now carries
  `upload_ms_mean`, and it stands when that dwarfs the lag, as `bandwidth_cap` does.
- **A run stored as the app starts shows.** The app took its first fingerprint of the run store
  on its first one-second tick, after it had listed the runs: a run the CLI stored in between
  was taken into the fingerprint and never listed until the next change. The fingerprint is
  taken before the first listing now.
- **The app's 9.x defects.** Prove shows core's plan and ETA before its first trial (a new
  `estimate` event) and its progress against them, not "0 trials finished" for 40 s; the run
  store is watched, so runs the CLI makes appear without a restart; Compare orders by time
  (newest first made a fix read +3864 %); Verify stays offered on a saved case after a later
  notice. In Chinese the headline and each finding's meaning are Chinese. The terminal app gets
  Alt+1/2 for its pages and keyboard drill in the heatmap.

- **`hung_requests` proves its timeout.** A cut request is now retried at once
  (`layers.retry.min_delay` beside `layers.timeout.io`): OpenDAL's first backoff, 1 s, held a
  worker as long as the hang, and the timeout alone could not show a gain. `lab://hang` (one GET
  in 50 stalls 2.5 s mid-body) proves it in a convergence test; its trials last twice the
  longest hang, so that the baseline pays the hang in full instead of being cut at the window.

- **A timeout set too short is named.** When most failures are the operator's own
  `TimeoutLayer` cutting requests the service was still answering, `errors` names
  `layers.timeout.io` (or `layers.timeout.op`, whichever is shorter) and says the timeout cut
  them; prove sizes it upward from the one that fired. 9.x called a 4 ms I/O timeout against a
  5 ms service lost connections and said "fix credentials, permissions". `invalid_run` no
  longer mentions the SLA that 10.0 removed.
- **Retries that are missing or run out are named.** When most failed operations are transient
  failures (5xx, lost connections) that no retry recovered, `errors` names `layers.retry` (no
  RetryLayer) or `layers.retry.max_times` (attempts ran out; prove sizes it). A reset the retries
  gave up on, which OpenDAL marks permanent, counts as transient. 10.0 said "fix credentials,
  permissions" of a flaky service behind `max_times = 0`.
- **Presets `lake` and `dataset`.** `lake` is a table in a lake: parquet scans that read the
  footer by suffix range, manifest stats and small manifest reads. `dataset` is a training scan:
  whole reads of medium files, every file once per epoch in a shuffled order. The order is the new
  access `shuffle` (`--set access=shuffle`), which `dataset` uses unless another access is given.
- **A large write sent as one PUT is named.** Writes of 16 MiB or more that go up in one request,
  most of whose time is the upload, are a `slow_multipart` that names `write.chunk` (with
  `write.concurrent`): prove splits the write into parts, four at once, and sizes the part.
  Proved on `lab://uplink` with 32 MiB single PUTs.
- **New finding `metadata_cost`: requests that carry no data.** Listings that walk more pages
  than the service needs name `list.limit` (prove returns it to the service's own page); reads
  that stat each object before reading it are named as the application's to change (a suffix
  range, a known length), not a layer. `list.limit` is a new `[list]` section of the operator
  (`lister_with().limit()`), and the `list_paged` operation is gone: `list` pages by
  `list.limit`. The new `lab://listing` (a list page costs 25 ms more than a GET) proves it.
  Recursive against per-directory walks (planned) was not added: it changes what a listing
  returns, so it is the application's choice, not a setting to size.
- **A service that closes its connections is named, not blamed on the client.** When keep-alive
  is on but most requests still open a connection, far more than were ever in flight,
  `cold_connections` says the service (or a proxy in front of it) closes them, which is not a
  layer, and `prove` refuses it. 10.0 named `http.version`, a remedy that would not hold a
  connection the server drops. The new `lab://churn` (`Connection: close` after every response)
  proves it in a convergence test. `http.pool_idle_timeout` and `http.pool_max_idle` (planned)
  were not added: the client's pool keeps idle connections without limit for 90 s, longer than a
  run, so only the service churns them.
- **Counted findings stand beside a busy client.** `cold_connections` (when fewer than 80 % of
  requests reused a connection) and `repeated_reads` count requests rather than time them, so a
  saturated client no longer drops them. An operator with keep-alive off found only
  `client_bound`, at 0 % reuse: opening a connection per request was what kept the client busy.
- **Prove's default trial holds the run's operations.** Without `--trial`, a trial lasts long
  enough for four operations at the run's median latency (within the run's own duration), with a
  note. On a link that takes a second per 32 MiB write, the 1 s default finished no operation and
  the prove judged nothing.
- **Convergence for every remedy so far:** `http.keep_alive` (keep-alive off on the new
  `lab://dial`, where every new connection costs a 20 ms handshake),
  `layers.cache` (Zipf reads of small objects), `write.concurrent` (the new `lab://uplink`:
  every upload stream is read at 32 MiB/s) and `read.gap` (column chunks 2 MiB apart) are now
  proved end to end, like the rest.

- **An in-flight cap through a change in service time:** the request-rate check that tells a
  token bucket from a cap used the run's mean service time, so a cap whose service sped up
  (a macOS runner stalled for the first 1.3 s) "served more than the cap carries" and was
  refuted for a limit that "changed from ≈256 to ≈1357 requests/s". The check now applies
  Little's law within each window, with the service times of the requests served there.

- **Serial ranges beside a lagging client:** a scheduling lag just over the saturation threshold
  (5.38 ms at 9 % CPU on macOS CI) dropped `small_ranges` whose first bytes took about 20 ms. It
  stands now while the lag is below half its mean time to first byte.

### Evaluated and not taken

- **AIMD as the remedy for `rate_limit`.** On `lab://ratelimit` (a fixed 100 requests/s),
  `AimdLayer` with OpenDAL's defaults ran at 33 operations/s with p99 ≥ 728 ms in 1 s trials and
  38/s with p99 ≥ 1.06 s in 5 s trials, where the sized `concurrent_limit.http = 1` ran at 71/s
  with p99 ≥ 228 ms: halving on every throttled second takes the rate well below the bucket.
  The sized cap stays the remedy; `layers.aimd` is there for a quota that moves.
- **Hedging (`HedgeLayer`) against `tail_cut`.** 400 reads with a 2 s straggler every 20th: no
  layer 40.2 s (p99 2.0 s); `tail_cut` 3.2 s (p99 55 ms); a hedge after 50 ms 1.3 s (p99 53 ms;
  it also catches the stragglers before tail-cut's 32 samples); after 200 ms 4.4 s (p99 203 ms).
  A hedge is as good only with its fixed delay set by hand to what tail-cut learns (OpenDAL's
  default is 5 s), and it covers reads and stats, not writes. `tail_cut` stays the remedy.
- **`layers.concurrent_limit.{read,write,list}`:** no finding detects reads that starve writes,
  and a field no finding proposes is not added (one finding, one remedy).
- **Sizing batch deletes by the service's `batch_max_operations`:** OpenDAL 0.59 ignores the option
  (deprecated). S3 batches up to 1 000 keys a request by default, the most it accepts, so there is
  nothing to size. A workload that deletes one key a request is the application's to change (one
  `Deleter` for many keys), not a layer.
- **`http.pool_idle_timeout`, `http.pool_max_idle`, `list.recursive`:** see the findings above.

## v9.12.0 — 2026-12-03

`docs/design/v10-plan.md`: the evaluation of oprobe 10 and of what the dependencies now offer. 9.12
takes what needs no break. No command, flag, finding, preset, config key or file-format major was
added.

### Fixed

- **App: a logout or shutdown during a run or a prove** now asks "Stop and Quit" on Windows and
  Linux too, so the run prefix is cleaned up. Before, only macOS asked. Cancel keeps the session
  running.

### Changed

- **Dependencies:**
  - nsh 0.8;
  - rustls 0.23.47: a TLS 1.2 write past the cipher suite's limit is an error, not dropped;
  - jsonschema 0.64 (dev);
  - pin-project-lite 0.2.19, replacing a yanked release.

### Evaluated and not taken

- **`ReaderOptions::prefetch` with `read.concurrent`:** no measurable gain in the lab (581 MiB/s
  either way).
- **Telling a moving quota from an in-flight cap by the share of refusals at the high level:** the
  shares overlap, so it stays for 10.0's adaptive remedy.

### Tests

- The parquet `small_ranges` convergence prove runs 2 s trials. One 1 s trial lost to a macOS
  runner stall had left it inconclusive.

## v9.11.0 — 2026-12-02

`docs/design/v9.11-plan.md`: the 9.11 brief checked claim by claim against 9.10.0. Each defect was
reproduced by a failing test first; five claims were rejected with evidence. No command, flag,
finding, preset, config key or file-format major was added.

### Fixed

- **Cache accounting.** A read that joined a cache fetch already streaming (foyer's herd waiter)
  counted as a hit, its wait as cache time. One `TraceLayer` on two operators could charge one
  operator's operation to the other's pending cache lookup of the same path. Lookups are now held
  for the whole fetch and keyed by service and path.
- **A `tail_cut` configured too loosely hid its stragglers** ("No finding", p99 unchanged), and
  `prove` could not change it. The stragglers are now replayed against the layer's defaults, and
  `prove` names the values that differ from them (`layers.tail_cut.min_deadline=50ms`).
- **Compare no longer depends on the order of the runs.** `show NEW OLD`, the app's usual
  selection order, lost the prove's "expected … observed" line, and a trace had to come first for
  its reproduction line. A comparison with a trace no longer claims "the same workload", and two
  traces no longer claim "the same operator". Two traces that started in the same second no longer
  share an id.
- **"Ran a different workload"** no longer appears for a warm-up raised by the run's own
  `tail_cut`. Nested settings read field by field (`dataset.objects 64 vs 128`), not as JSON.
- **Unaborted uploads.** An upload the run could not abort is a warning of the run, in text, JSON
  and the app. Before, the terminal printed "removed (verified)".
- **Reproduction:**
  - range reads reproduce on objects that hold their ranges;
  - the endpoint keeps the URL's scheme (`https://h:9000` was recorded as `http://`).
- **Key hiding:** a request outside any operation hides its error's paths for every backend.
  `key-marker` is hidden.
- **The timeline** counts throttles and dials past an operation's 512th request.
- **A rate nothing served could check is low confidence.**
- **A sweep no longer removes the marker of a run that is still creating it.**
- **App:**
  - Reproduce takes its own duration and opens beside its trace in Compare, as Verify does;
  - on an opened trace, Show in Files reveals the file and Delete is not offered;
  - Findings and Details carry the "whole run" badge under a range;
  - with no runs left, New Run opens on `lab://demo` again.

### Added

- `prove --save` ends with its next step: the saved file on the run's workload, then
  `oprobe show RUN last`.
- Tests:
  - a convergence test that misses its finding says why;
  - the parquet ceiling test reads the client's view of in-flight requests one-sided.

## v9.10.0 — 2026-12-01

`docs/design/v9.10-plan.md`: a review of 9.9.0 in five parts (the trace layer, the engine and
store, analysis and prove, config and CLI, the app), and a walk through the loop. Each defect was
reproduced by a failing test first. The theme: applying and verifying a proven change did not
work. No command, flag, finding, preset, config key or file-format major was added.

### Fixed

- **A run of a proven `op.toml` now measures the change.** `TailCutLayer` cuts nothing in its
  first 10 s: `prove` warmed its trials past that, `run` did not, so an 8 s run of the saved file
  showed p99 unchanged. A run whose operator carries the layer now warms up as long, and says so.
- **A configured `TailCutLayer` no longer hides the stragglers it lets through.** The finding was
  switched off whenever the layer was configured, so that run read "No finding".
- **Cache misses were counted as hits.** `FoyerLayer` fetches a miss on a task of its own, out of
  reach of the lookup: a run that missed 98 % of its reads reported a hit ratio of 0.86, and the
  fetch's requests belonged to no operation. The fetch now runs in the read that missed, in
  `oprobe-trace` for embedders too.
- **Secrets:** the SSE-C key (`aws_sse_customer_key_base64`), `aws_sse_kms_key_id` and
  WebHDFS's `delegation` token were stored and printed; every option of every service is now
  classified by a test. A proxy's password reached `diff.toml` and the prove file. A secret
  holding `${` was echoed in its error.
- **Requests after the 512th of an operation count:** their bytes, API, status, budget and time
  on the network were dropped (a 10 GiB upload in 8 MiB parts read 4 GiB sent).
- **A limit that changes reads its own rate on each side** (150/s read as up to 214/s), and can
  be found with high confidence.
- **A trace of an S3-compatible service (R2, B2, Wasabi, MinIO) reproduces against it,** not
  against AWS: trace files record where their requests went (`service.endpoint`, additive). A
  reproduction's objects hold the ranges it reads.
- **Trace privacy:** a key holding `?` or `&`, a listing's cursor, and the URL of a request that
  belongs to no operation are hidden too.
- **Stopping:** the record of uploads a run could not abort is kept (the open-write loop erased
  it 200 ms later); the app records open uploads when it stops jobs, as the CLI does; two runs
  that mint the same id no longer share a prefix; a killed run's unfinished run file goes with
  its marker.
- **`--set options.root` or `options.bucket` that contradicts the URL is refused,** instead of
  being used while the output showed the URL.
- **App:** a verb's distribution is exact (it read bucket bounds: p99 5 s beside a table saying
  3.02 s); the last interval after a stop no longer shows a surge; Prove on a trace reproduces it;
  the prove objective follows the run's finding and stays fixed while a prove runs; a heatmap cell
  lists the filtered verb; Compare shows failures, retries and throttling per second; Save no
  longer shows the saved values as the run's.
- `retry.factor` is written as typed (`1.1`), the generated Rust keeps a lab target's `?root=`,
  and `Handle::save` takes the aggregates and the rows together.

### Added

- **Verify.** `show A B` and the app's Compare say what a stored prove of A expected and what B
  observed, when B runs the proven candidate: `prove … expected goodput +30.5 % [+18.1, +44.2];
  this run observed +27.0 % (within the proven interval)`. After Save, the app offers **Run With
  Saved Operator (用保存的 Operator 运行)**: the run's workload on the saved file, opened beside
  the run it was proved on.
- **A reproduction says whether it reproduced:** Compare of a trace and a run marks each of the
  trace's findings ✓ or ✗, and says what to raise before proving.
- **Takeaways:** an inconclusive prove says whether the change is within noise (decide on cost)
  or needs more pairs or longer trials; Retries show the wait per retry against `Retry-After`.

## v9.9.0 — 2026-12-01

`docs/design/v9.9-plan.md`: a review of 9.8.0 against three proposed workstreams. Each defect was
reproduced by a failing test first; four claims were rejected with evidence, and most of the
proposed observability already existed. No command, flag, finding, preset, config key or
file-format major was added.

### Fixed

- **A write that a timer cut is no longer stored twice.** When `layers.timeout.io` or a tail cut
  cut a write that went through beneath it, `RetryLayer` wrote the chunk again, and OpenDAL's
  multipart writer stored it twice: 10 MiB went in, 15 MiB were stored, and no operation failed.
- **Replay never sends one account's secret to another.** A stored run's secrets were filled in
  when only the URL and the endpoint matched, so an `r2://` or `azblob://` operator of another
  account, or one behind another proxy or with TLS checks off, took them. Every option that is
  not a secret is compared now, and an endpoint's password is no longer printed in the error.
- **An object key no longer reaches a trace file through a URL.** A scope knew at most 64 keys,
  so a batch delete's 65th path was kept in its request's URL. The path of every URL in an error,
  and its key-naming query values, are hashed now.
- **An abort cut while a cut write still ran now aborts.** The upload was dropped with its
  writer, unaborted.
- **An `--idempotency-key` retry still names the writes its stopped run left open.**
- **A short or bursty run no longer reads a token bucket above its rate** (5/s read as 5.7/s,
  100/s as 121/s and 137/s), which `prove` sized from.
- **An empty write is a request** for `--max-requests` and the stop.
- **A writer with nothing to abort no longer holds a stop for 45 s**, nor is it named as an
  upload left open.
- **An errored run names the uploads it could not abort**, in its error and for the next run.
- **An `https://` target's path is decoded once** (`my%20dir` was requested as `my%2520dir`), and
  **`lab://NAME?root=…` keeps its root.**
- Two lab tests that macOS CI could not decide get enough evidence: a longer bandwidth run, and
  up to 8 pairs for the worse-prove case. Nothing is retried or skipped.

### Added

- **A trace reproduces its own workload.** The run a trace names keeps its operation mix (a range
  read at the size it read, a write at the size it wrote) and, when it found a hot key, its key
  popularity (`--set mix=…`, `--set access=hotset:F/P`). It uses existing workload keys and is a
  workload like the trace's, not a replay.
- **App: Reproduce This Workload (复现此负载)** takes Prove's place on a production trace. It opens
  New Run on that workload, planned first.
- **App: files opened from outside the store join the sidebar**, so a trace compares with a run,
  or a trace taken before a rollout with one taken after.
- **A time range has its own slowest 1 % and hot keys** (`show --since` JSON: `range.tail`,
  `range.hot_keys`).
- **Evidence:** the requests served per second at each in-flight level beside the throttled
  share; each hot key's share of requests beside its share of throttling; a prove's A and B
  latency tails, pooled over their trials; the waterfall names each request's connection
  (`conn#3 warm`).
- **App:** Connections waits behind a disclosure on a run with no finding and no failed dial.

## v9.8.0 — 2026-11-30

`docs/design/v9.8-plan.md`: a deep review of 9.7.0. Each fix was reproduced by a test first, and
§7 records the outcomes and the lab numbers. No command, flag, finding, preset, config key or
file-format major was added.

### Fixed

- **No object key reaches the `.oprobe` file or an exporter through an error text.** 9.7 hid
  only the operation's own path. `rename`'s and `copy`'s source, a writer's `copy_from` source and
  every path of a batch delete are hidden too, and so is every path of OpenDAL's error context. A
  key in a URL is found however the service encoded it: with `keep_http_transport`, OpenDAL's
  encoding and GCS's `%2F` were kept.
- **A supervisor's kill no longer loses the record of open multipart uploads.** `docker stop` and
  Kubernetes send SIGTERM, then SIGKILL, with no second signal; the uploads still open are now
  recorded from the first signal on. They are recorded beside the run's marker, which is never
  rewritten (a kill mid-rewrite left a marker no run could read), and a persisted dataset's
  uploads are recorded too.
- **The note about uploads a stopped run left open is saved in the next run's report**, so the
  app and `show` see it. Until now it went to stderr once, and nowhere when that run failed.
- **A stopped dataset upload no longer deletes a complete dataset when the service fails.** A 503
  on the manifest's `stat` read as "no manifest".
- **A bucket's rate is no longer read above it.** With a few milliseconds of timestamp noise, the
  best of every stretch read a 100/s bucket at 113/s on average (up to 152/s), and `prove` sized
  its remedy from that. The rate is now the upper quartile of disjoint stretches.
- oprobe-trace: a chunk that starts while a failed chunk of the same read backs off is no longer
  taken for its retry. Its success made the failed read a success.
- Analysis:
  - The finding's confidence is the chart's when the chart's is lower (9.7 reconciled the
    chart's only).
  - A request issued before the window that reached the server after it opened counts in the
    in-flight levels.
- A clean run gives one next step. The headline named a ramp while `next` said four times the
  concurrency; on `memory://` there is no ceiling to look for, and no such step.
- After `prove --save`, the next run is the saved file, without the change again as `--set`.
- A bad `[defaults.budgets] max_duration` is a `config.invalid` error that names the key, in
  `prove` as in `run`.
- `oprobe run foo://bar` no longer suggests `cos`.

### Changed

- The release workflow runs the aarch64 Windows archives on an ARM64 runner before publishing.
- The docs:
  - `prove`'s default objective is the finding's (the tutorial and the glossary said goodput).
  - getting-started's samples and the Chinese README are current.
  - cli.md documents `--config` and run labels; v6.md and AGENTS.md list the twelve schemas.
  - The report schema no longer mentions exit 3, the tuner or knobs; the run's checks are
    documented.

## v9.7.0 — 2026-11-30

`docs/design/v9.7-plan.md`: a deep review of 9.6.0. Each fix was reproduced by a test first, and
§7 records the outcomes and the lab numbers. No command, flag, finding, preset, config key or
file-format major was added.

### Fixed

- **A second `close` or `abort` on a traced writer, deleter or copier no longer panics.** It
  returns OpenDAL's own error, as without the layer.
- **Object keys stay out of the `.oprobe` file and away from exporters.** An error text no longer
  carries the key: it is replaced by its hashed form, as for `key`. A custom `Exporter` now gets
  each record already redacted.
- **A hard stop no longer leaves billed multipart uploads unreported.** On a second Ctrl-C or a
  CI cancel, the run's marker records the uploads still open. The next run on the target names
  them, with the lifecycle rule that reclaims them (`AbortIncompleteMultipartUpload`), and the
  stop message says so. OpenDAL cannot list uploads in progress, so they cannot be aborted later.
- **A stopped dataset upload no longer deletes another process's complete dataset.**
- **In-flight levels no longer read low at the window's start.** The requests still in flight
  from the warm-up count.
- **`prove` judges a finding on its own objective** (p99 for `throttling` and `rate_limit`). Until
  now it judged on goodput unless told, so the docs' own examples ended `inconclusive`.
- **`prove` prints its diff only for `improved`.** Otherwise it prints `change not proven: …`;
  the JSON keeps the diff. Its next step follows the verdict, and after `--save` it profiles the
  saved file.
- `[defaults.budgets] max_duration` paces the proof, as `--max-duration` does. Until now it only
  cut a trial part-way (exit 4).
- The brief says the headline once.
- oprobe-trace, linking retries:
  - A retry held for a `ConcurrentLimitLayer` permit while other operations run is still the
    same operation.
  - A stream read cut by a timeout beneath `RetryLayer` is one operation.
  - The retry of a cut lister, writer, deleter or copier call is attributed to its operation.
  - A coalesced read keeps its chunk's failure.
- oprobe-trace: `http.client.active_requests` no longer counts requests waiting for their
  `max_inflight` permit.
- Analysis:
  - A bucket's rate is read from its stretches of heavy traffic: light traffic made it read
    low, 89/s for 100/s.
  - The chart and the finding read one in-flight ceiling.
  - A warm-up operation's requests keep its key.
- Stopping waits at most 45 s in all, as documented (it could take ≈75 s).
- The app's Operator view shows `layers.concurrent_limit.operations` and `layers.retry.factor`.

### Changed

- `remedy.text` ends with the remedy's trade-off, so the JSON carries it too.
- The error codes `usage.unknown_baseline`, `run.sla_failed` and `run.regression` are removed:
  nothing raised them.
- The docs:
  - SKILL.md names the fields `findings[].remedy.{path,with,text,next}`.
  - The exit codes are presented as a contract for scripts, not a CI gate.
  - The seven OpenTelemetry instruments are listed, and the set is fixed.
  - The README says that on Linux the native window comes with the desktop build.

## v9.6.0 — 2026-11-29

`docs/design/v9.6-review.md`: twelve claims checked, each reproduced before it was fixed, and
four rejected with the evidence. No command, flag, finding, preset, config key or file field was
added.

### Fixed

- **oprobe-trace's `otel` feature is on `opentelemetry` 0.32 again**, the version OpenDAL 0.59's
  `opendal-layer-otelmetrics` uses. Since 9.4.0's move to 0.33, one meter provider could not
  feed both layers.
- **A limit's rate is the rate it served while its bucket was empty.** Traffic in bursts with
  idle lulls read low: 77/s for a bucket of 300/s. `lab://ratelimit` now selects `rate_limit` in
  19 runs of 20 (13 in 9.5), at 96.7–99.7/s.
- **A time-varying limit is no longer taken for an in-flight cap.** A cap throttles nothing
  below its ceiling on either side of the change. `lab://timevarying` now selects
  `time_varying` in 19 runs of 20 (16), and `inflight_limit` never (3).
- oprobe-trace: the requests, throttled answers and retries of an operation spanning a
  `save_and_reset` land where they happened, not as far into the new window as it had run
  before it.
- oprobe-trace: one rule for calls cut in flight:
  - A stream or lister cut inside a call, and a deleter or copier dropped before `close`, are
    `cancelled`. All of them read as successes before.
  - A stop between calls is still a success.
  - A read attempt that a timeout cuts beneath `RetryLayer` is retried as the same read.
  - A retry abandoned during its backoff settles a second after the backoff ends, not
    10 minutes later.
- oprobe-trace: redaction sees through a second percent-encoding. A doubly quoted GCS path is
  a path, and credentials in a value encoded twice are removed.

### Changed

- The brief names what a remedy costs (a dim `note:` line), where you decide whether to prove
  it: FoyerLayer's whole-object fetches, a tail cut's re-sent requests, and chunked reads' extra
  requests.

## v9.5.0 — 2026-11-29

The plan of `docs/design/v9.5-plan.md`: the bugs 9.4.1 left "to confirm", each reproduced first,
CI off Node 20, one live OpenTelemetry metric, and a shorter `prove`. No command, flag,
finding, preset, config key or file field was added.

### Added

- **`http.client.active_requests`** (OpenTelemetry, the HTTP semantic conventions' up-down
  counter): the HTTP requests in flight now, by method, server address and port. It is the
  live count behind the in-flight ceiling oprobe fits. Your own `Exporter` hears each
  request's start and end in the new `on_request_start` and `on_request_end` hooks. Both have
  no-op defaults, so existing exporters build unchanged.

### Fixed

- **A write that timed out but was stored is no longer `corrupted`.** A failed write kept the
  CRC of its slot's previous write, so the integrity check reported false corruption in
  exactly the timeout and tail-cut runs oprobe is for.
- **A multipart upload is no longer orphaned when a timer cuts its creation.** A `TimeoutLayer`
  or `TailCutLayer` that cut the write creating the upload lost the upload id. The upload then
  stayed on the target, billed, with nothing reported. The write now runs to its end beneath
  the timers, and the abort finds the upload.
- **oprobe-trace: an attempt that a timeout beneath `RetryLayer` cuts is the same operation.**
  It counted as a second operation, `cancelled`, and its retry went unscoped. This affected
  applications that embed the layer with `retry_notify`.
- oprobe-trace: a scope held for a retry that never came expires at the next snapshot. It is
  never linked to a later, unrelated retry.
- A stopped open-loop run no longer counts the next arrival as missed, at 1 µs.

### Changed

- **A target URL's path is percent-decoded**: `s3://bucket/my%20data` profiles the prefix
  `my data`, as every SDK reads it, not `my%20data`. `s3://bucket/my data` was encoded into the
  prefix `my%20data` before. `fs://` keeps a plain path verbatim, Windows paths included. A
  `?root=` beside a path, which the path silently overrode, is now a usage error.
- `prove` keeps the note on its method (the order of the pairs and the interval) out of its
  summary. The JSON (`notes`) and `show PROVE` keep it.
- CI actions moved to their Node 24 majors: `checkout` 7, `upload-artifact` 7,
  `download-artifact` 8, `cache` 6, `setup-go` 7, `attest-build-provenance` 4,
  `action-gh-release` 3. Dependencies: `jsonschema` 0.63 (tests), `percent-encoding` (already
  in the build through `url`), and every compatible update.

## v9.4.1 — 2026-11-28

The plan of `docs/design/v9.4.1-plan.md`: two `prove` fixes, a limit per key read closer to its
rate, and the lab tests' failure rates measured (20 runs each). No command, flag, finding,
preset, config key or file field was added.

### Fixed

- **`prove hung_requests` brings a retry when the operator has none**: the remedy is a timeout
  that cuts a hung attempt *and* a retry that re-issues it. Without a retry the cut attempt
  failed the operation, and the trial measured errors instead of the remedy.
- **A sizing that ran no trial is unmeasured, not infeasible**: when the trial limit or the
  budget came before the first sizing trial, `prove` said no value met the goal. It now tests
  the start value and says why it was not sized.
- **A limit per key reads closer to its rate** (B3): `lab://hotkey` (40/s per key) read
  16–43/s, mean ≈ 30, and once fell under the test's band on Windows CI. It now reads
  26–53/s, mean ≈ 38. Each throttled key now weighs its throttled responses: the plain median
  was the cold keys', which a burst throttled once. The fit's search also reaches further
  above what a key was served while throttled. The figure is still rough, and `prove` never
  sizes it: the remedy is the key layout.

## v9.4.0 — 2026-11-28

The plan of `docs/design/v9.4-plan.md`: current dependencies, a trace and an OTel feed that
say more, a loop that hands off with the traffic's shape and shows what a remedy costs, and
the rate limit's figure fitted right. No command, flag, finding, preset or config key was
added; the file formats take only optional fields.

### Added

- **A trace says whether its retries were linked** (`resilience.retry_linking`): without
  `Handle::retry_notify()` every attempt is an operation and no retry is counted, which
  `show` and the app now say, with how to link them.
- **OpenTelemetry**: the stage metric splits `connect` into `dns`, `tcp`, `proxy` and `tls`;
  the standard `http.client.request.body.size` and `http.client.response.body.size`; and
  `oprobe.http.client.retries` with `oprobe.http.client.retry.backoff.duration`, by
  `oprobe.retry.reason` (`Exporter::on_retry` for your own exporter).
- **`prove` shows the cost side**: requests per operation and bytes moved per byte read or
  written, beside the latency and the shares (trials store `backend_bytes` and
  `logical_bytes`).
- **The run a trace suggests reproduces its traffic**: `-c` from the operations the
  application kept in flight, `--object-size` from what it read or wrote whole.
- **A clean run names one next step**: no layer to add at this load, and the same run at four
  times the concurrency (twice the rate of an open loop) to look for the ceiling.
- **A remedy with a cost names it** (`note:`, Trade-off in the app): FoyerLayer's whole-object
  fetches and stale reads, a tail cut's re-sent requests, chunked reads' extra requests.

### Fixed

- **The rate a `rate_limit` reports is the service's** (A3, open since 9.3.3):
  `lab://ratelimit` (100/s) read as ≈172/s; it now reads 99–100/s. The reported rate is at most
  what the service served over its throttled stretch.
- **A limit per key wins over a global one when the throttling concentrates on a key**: the
  key fit now counts that its hot key took more of the throttled responses than of the
  requests, which no global limit explains. On `lab://hotkey` the global bucket tied with
  it and won on one run in four (the first 9.4.0 release run stopped on it).
- The lab counts a request in flight until its response body is sent, not only its headers.
- An operation that started before `save_and_reset` lands in the interval it ended in, not
  its whole latency into the new window.
- A finding's evidence says each fact once.

### Changed

- Dependencies: `rand` 0.10, `toml` 1, `toml_edit` 0.25, `opentelemetry` 0.33 (the `otel`
  feature), `nsh` 0.7.2, and every compatible update. `rand` 0.10 draws other values from a
  seed: a dataset persisted by 9.3 (`--set persist=true`) is made again under a new name, and
  a seeded run's objects and key choices differ from 9.3's.
- The stage metric's `connect` value is gone: query `dns`, `tcp`, `proxy` and `tls`.

## v9.3.5 — 2026-11-28

The confirmed bugs left by 9.3.4 (`docs/design/v9.3-review.md`, "9.3.5"): retries a reader
split in two, a save a full disk could empty, a replay that lent its keys to another endpoint,
budgets and lab faults that missed deletes, and a pairing slip in `prove`. No command or flag
was added; the file formats are unchanged.

### Fixed

#### Safety

- **A replay re-attaches an operator file's secrets only for the endpoint the file names.**
  The endpoint is compared both ways, with `${NAME}` references expanded: the keys of an
  `op.toml` without an endpoint are no longer sent to a run's custom endpoint.
- **`fs://` and `memory://` charge one request per deleted path and per list page** (1 000
  entries), not one per deleter or lister.

#### `oprobe-trace`

- **A read whose first attempt failed and was retried is one operation**, also with a
  snapshot taken during the backoff (it was two, one of them failed).
- **`save` and `save_and_reset` reserve the file's room before they take anything**, and
  refuse a directory: a full disk or a directory destination leaves the window and its rows
  in memory.
- A `Range: bytes=0-18446744073709551615` header no longer overflows the range length.
- An object path with an encoded slash (`dt=2026-01-01%2Fsession_id=abc`) is not redacted as
  a query parameter.

#### Numbers

- **`prove` pairs its trials before it leaves out a missing value**: a zero in two different
  pairs shifted every later pair onto its neighbour.
- A secondary metric's noise floor reads the order each pair ran in.
- **The lab faults and throttles a workload's deletes**; only the run's cleaner and multipart
  aborts are spared.

#### Usability

- A command's final error and hint are never dropped behind a full stderr queue.
- SIGHUP or SIGTERM while the terminal app runs exits 130, also when the hangup made the
  app's I/O fail.

### Changed

- A run that set `--set options.endpoint=…` on an operator file or a configured operator
  without an endpoint is replayed (`prove`, Run Again) without that operator's secrets: the
  environment's credentials apply. Put the endpoint in the operator to keep them.

## v9.3.4 — 2026-11-27

The fixes of the fresh review of 9.3.3 (`docs/design/v9.3-review.md`): credentials a replay
could send to the wrong place, budgets and rates that did not hold, data `oprobe-trace` could
lose, numbers that were wrong. No command or flag was added; the file formats are unchanged.

### Fixed

#### Safety

- **A replay sends only the credentials of the operator the run used.** A run stores an
  operator file by its canonical path, and `prove` (and the app's Run Again) takes redacted
  secrets back only from an operator with the run's URL and endpoint; another one is refused
  (`config.invalid`), or replaced by the run's own URL.
- **`--rate` is bounded to 0.001–1 000 000 ops/s.** `1e9` hung the run past Ctrl-C and SIGTERM;
  `1e-20` panicked and left the dataset on the target. A panic inside a run still cleans up.
- **Budgets cover the dataset upload and the preflight of `fs://` and `memory://`.**
  `--max-requests 10 --objects 2000` wrote 2 005 files.
- **A dataset larger than `--max-bytes` is refused before anything is uploaded**, and objects
  are generated in 8 MiB pieces (`--object-size 64GiB` aborted the process).

#### `oprobe-trace`

- A completion racing `snapshot_and_reset` lands in the new window's intervals.
- `save` and `save_and_reset` to a path that cannot be written fail with nothing lost.
- Concurrent saves to one path each write a whole file.
- The exporter sees each request as it is captured, and a failed call that is not retried
  within a second, without waiting for a snapshot.
- A read dropped before it returns completes its operation, as cancelled.
- Ended operations leave no retry scope behind; a full map evicts its oldest entry.
- The sampler stays within `max_rows` with operations of many requests.
- The object size slice holds only reads and writes that moved their data.

#### Numbers

- **Throttling is charged with the backoff after its 429/503 only**, not after 5xx.
- **An open-loop window runs to its deadline** (`--rate 2 -d 2s` measured 1.5 s).
- **A constant `--rate` keeps up beyond the timer's resolution** (20 000/s reached 3 256).
- A `--since` range to the end of the window keeps the requests sent as the window drained.
- A persisted dataset is named after its size distribution too.

#### Usability

- An unset warm-up takes at most half the window, so a short run can be proved.
- A flag and a `--set` of the same setting that disagree are refused.
- `show FILE` takes a run file whatever its name; a damaged run is listed as damaged.
- `[defaults] color` applies; `show --list -n` is documented; `--dry-run`'s ETA honours
  `max_ops`; a multi-operator run names its runs; `show --rm PROVE -o json` lists its trials.
- Hints name only flags that exist (a test scans every message), the config file has its
  own hint, a JSON usage error names the missing argument, and the app no longer offers a
  remedy the core does not have.
- `--save` writes through a symlinked `op.toml` and keeps its mode.

### Changed

- Runs of `fs://` and `memory://` count every call against `--max-requests`, the dataset
  upload included (about 260 requests by default): a budget that left room for the window in
  9.3.3 may now stop the run before it measures.
- `-c 4 --set concurrency=8` is refused instead of running with 8.

## v9.3.3 — 2026-11-27

A correctness pass on what 9.3.2 left: memory an idle embedded operator could take, uploads a
stop could still leave behind, a release workflow that tagged before it tested, and two
variance estimates that cost `prove` most of its power. No command, flag or file format
changed (`oprobe.trace/9`, `oprobe.run/7`, `oprobe.report/7`, `oprobe.prove/9`,
`oprobe.events/9`, `oprobe.operator/6`).

### Fixed

#### `oprobe-trace`

- **An operator idle for days no longer allocates gigabytes when it wakes.** The recorder
  pushed one interval, each with a 184 KiB latency histogram, for every 10 s of silence before
  it archived any: about 260 000 histograms (≈ 47 GiB) after 30 idle days. An idle gap is now
  one archived span, and an interval allocates its histogram with its first operation: memory
  and time stay `O(MAX_INTERVALS)` however long the silence.
- **Redaction no longer truncates Hive-partitioned keys**, and catches escaped headers. A
  `name=value` path segment (`s3://b/dt=2026-11-27/session_id=abc/part-0.parquet`) is a place,
  not a parameter, and stays whole; an `Authorization` header escaped inside a JSON string
  (`{\"Authorization\": \"Bearer …\"}`) is redacted.
- **A response with an unparsable `Content-Length` or `Content-Encoding` through a kept
  transport** (`Config::keep_http_transport`) is recorded as a failed request that would fail
  again, as the instrumented transport records it, instead of passing through and being
  recorded as a body its reader aborted.
- **Retransmits of a fresh connection's first request are charged to it.** The socket lookup
  runs off the worker thread and can finish while the first request is in flight; its counter
  was then taken as the baseline and those retransmits were lost.
- **A GCS resumable session's DELETE (and any `upload_id` DELETE) is an abort**, not an upload
  part: a stopped run's gate counted, refused and cut it like any other request.

#### Stopping and cleaning up

- **A measured timer can no longer cut an abort, and a throttle or backoff no longer outlasts a
  stop.** `TimeoutLayer` and `TailCutLayer` wrap `Writer::abort` like any call: an abort slower
  than `layers.timeout.io` was dropped half-way and the upload stayed. And a write waiting in
  `ThrottleLayer` (or a retry's backoff) when the run was cancelled sent nothing the gate could
  stop: the session waited out its 45 s grace, then reported the upload as left behind. A layer
  beneath the measured ones now runs the abort on a task of its own (the next attempt waits for
  it), and once the run is cancelled aborts every upload whose writer waits between two calls.
- **Conditional writes are owned like every other writer**, so a write session behind
  `if_not_exists` / `if_match` is aborted unless it completes.
- **A persisted dataset is never deleted by a run its gate stopped.** With `persist`, any failed
  read of `_manifest.json` (a spent budget, a cancellation) was taken for an incomplete dataset:
  the run uploaded it again over the shared objects and, stopped by the same gate, deleted them
  with the ungated cleaner. Only a manifest that does not exist sends the dataset back to upload.
- **A full stderr no longer blocks a stop.** A stderr open but read by nobody (a terminal paused
  with Ctrl-S, a pipe nobody drains) blocked the write that filled it, and the signal handler's
  "stopping…" waited behind it: the second Ctrl-C, SIGTERM or SIGHUP was never seen and only
  SIGKILL ended the process. One thread now writes stderr; everyone else queues.
- **The app stops on SIGTERM, SIGHUP and SIGINT** as on Quit, in a window and in the terminal:
  the jobs stop and remove their test data, and the exit code is 130. A second signal leaves at
  once. The app was killed where it stood, its jobs' data and the terminal's raw mode left behind.

#### Run files

- **Thinning no longer runs away on large operations.** An operation with more rows than a
  thinning level holds (a multipart upload of many parts) raised the level at every call until
  each kept row stood for 2^62 operations, corrupting every weighted quantile. A level now rises
  once a kept operation fills it. A decoded weight that is not a number between 1 and 2^53 is a
  damaged file, and a report block is refused by its count of values (at most 2^20) before it is
  built, so a crafted report of `[0,0,…]` cannot take many times its bytes.

#### Findings

- **`bandwidth_cap` offers `layers.throttle.bandwidth` only for a capped uplink.** The throttle
  shapes writes; on capped response bodies it is no remedy, also when the workload writes
  beside its reads (9.3.2 offered it then).
- **A token bucket with a large burst reads its own rate.** The fit tried bursts up to 0.3 s of
  the rate and rates from 0.85 of what was served while throttled: a bucket of 50/s with a burst
  of 200 read as 64/s. It now tries bursts up to 10 s and rates from 0.7: over 64 simulated
  buckets the median error fell from 11.6 % to 4.5 % (54 within 10 %, against 23), and all are
  found (one was missed).
- **`tail_stragglers` exempts uploads through a kept transport**, as `hung_requests` already
  did: there connecting and sending the body are inside the time to first byte.

#### `prove`

- **The spread is order-adjusted, and the noise floor paired.** The crossover estimate cancels an
  order effect (the second trial of every pair running better or worse), but its spread was the
  SD of all pairs, which took the effect in; and the noise floor came from each arm's
  consecutive trials, which took in any drift both arms share although the pairs cancel it. The
  spread is now the pooled within-order SD (from the fourth pair; the third look keeps the SD of
  all three) and the floor comes from consecutive paired differences of the same order. The
  sequential boundary was recalibrated for the new statistic (4 000 000 simulated proofs per
  plan, crossing rate 4.0 %; 3.98 to 4.00 % on fresh ones). On seeded simulations a +15 % change
  at a 5 % trial noise was found in six pairs in 78.6 % of proofs without an order effect, but
  in 1.1 % under one and 2.0 % under a common drift; now in 66 to 70 % under either, and in
  99.5 % with twelve pairs (27.9 % and 4.5 % before). The price is the pooled spread's degree of
  freedom: without either effect a six-pair proof finds that change in 69.8 % instead of 78.6 %.
  A change that is none is called in at most 2.4 % of proofs under order effects and drifts,
  for every plan from 3 to 12 pairs.
- **The generated Rust reads every `${NAME}` from the environment and registers its services.**
  A reference in a plain URL or in `http.proxy` was written literally (only option values were
  read); and `build_operator()` now calls `opendal::init_default_registry()`, without which
  `Operator::from_uri` finds no service under `opendal` with `default-features = false`.

### Release

- **A version is tagged only after its tests and every build passed.** The `plan` job created and
  pushed the tag before anything was tested (what burned `v9.3.1`); the tag is now created in the
  `publish` job, after every asset is built and attested, and a failed run leaves no tag.
  (The first run of this release stopped at that step: its check for an existing tag tested a
  pipeline's status, always true, and read a missing tag as one on another commit. Every test
  and build had passed, and no tag or release was left behind; the step was fixed and the
  release run again.)
- **No green crates.io job that published nothing.** Without `CARGO_REGISTRY_TOKEN` the publish
  steps show as skipped, with a warning and a line in the run summary.
- **The `oprobe-trace` dependency line works when pasted.** `oprobe-trace` is not on crates.io
  yet: `README.md`, `README.zh-CN.md` and `docs/embedding.md` give the git dependency on the
  release tag (a docs test keeps it on the current version).

### Changed

- **A new logo** (`packaging/desktop/oprobe.{svg,png,ico}`, the app icon and the README): the
  operator as an open ring, and the probe at its centre reaching out through the gap. One shape,
  one accent, legible from 16 px to the Dock. It replaces the waterfall-and-magnifier tile.

## v9.3.2 — 2026-11-26

9.3.1 was tagged and never released: the release workflow tags before it runs the tests, and
the tests failed (see Fixed). The tag `v9.3.1` has no release and no assets; 9.3.2 is what 9.3.1
was meant to be.

### Removed

- **Homebrew, Scoop, winget and crates.io for the binary.** None of them was ever published, and
  their jobs, manifests and documentation are gone. The binary ships as GitHub release assets
  (with `install.sh` and `install.ps1`) and installs from source with
  `cargo install --locked --git https://github.com/hxddh/oprobe --tag vX.Y.Z oprobe`.
  `oprobe-trace` remains the one crate published to crates.io, when the release has a token.

### Fixed

- **An in-flight limit met in bursts is no longer reported as a rate limit.** A token bucket
  that fits the throttled responses of a clean in-flight step restates the step, and the step
  is selected; 9.3 recognised that only when the bucket's rate matched what the limit carries
  when it is full (limit ÷ service time, within 35 %). Workers that back off after a 503 (a
  second, with OpenDAL's default retry) leave the limit mostly empty, so the bucket's rate was
  a fraction of that and the finding could read `rate_limit`, or a limit that "changed" during
  the run. A rate under what the limit carries no longer counts against it; a rate above it
  still marks a bucket, and the fitted burst, which the fit ties to the rate, is no longer
  consulted. The build tagged `v9.3.1` failed its own tests on this.

## v9.3.0 — 2026-11-26

9.3 is a truth-and-stop release. A deep review of 9.2 (`docs/design/v9.2-review.md`: a bug hunt on
the binary and two code-review passes) found that the weakest part of the loop was Explain:
several findings said the wrong thing on ordinary runs, a proof could be improved by failing, and
a few stop paths still left data behind. 9.3 fixes those. It adds no command and no flag. It
no longer promises to read what an older version wrote (see Removed); no format version changed.

### Fixed

#### Stopping

- **A closed stderr no longer costs the cleanup.** A terminal or SSH session that goes away, or
  `oprobe run … 2>&1 | head`, made the next progress line panic (`eprintln!`): exit 101, no
  cleanup, no saved run, the test data left on the target, also after the SIGHUP 9.2 handles.
  Nothing oprobe prints for stderr can fail now, and the first line a closed stderr refuses stops
  the command as a signal does: the requests in flight are cut, the multipart uploads aborted, the
  test data deleted, the partial run saved, exit 130.
- **Nothing is left when a run stops while it opens.** The preflight's probe object is deleted
  outside the budgets and the cancellation, also when its write failed: with `--max-requests 3`,
  or Ctrl-C between its write and its delete, 9.2 left `oprobe-run-<id>/.oprobe-preflight`. A run
  whose file cannot be created now removes the dataset it had uploaded. A run stopped while it
  opens fails as `run.interrupted` (exit 130) instead of "preflight: cannot list the target" with
  a hint to check the credentials.
- **Stopping is bounded.** A `CreateMultipartUpload` in flight when the run is stopped has 10 s to
  answer, and a stopped run waits at most 45 s for its uploads to abort before it cleans up; 9.2
  waited for both without a bound, so a stalled service hung the run after Ctrl-C. An upload that
  could not be aborted is named in the cleanup error.
- **A hint or a replay never retargets a run.** After a run that cannot be judged, `prove` hints
  the run's whole command (9.2: the operator alone, which sent a run on a local endpoint to the
  real service with ambient credentials). Run Again keeps the operator's values when only the
  workload changes in New Run (9.2 dropped them with the preset), and "Runs again as" shows the
  command the form will start. `skip_signature=true` is no longer taken for a signature and
  dropped from the stored operator and the replay command.
- **Budgets say what happened.** A request body that does not fit in what is left of `--max-bytes`
  is refused with "the next request (8.0 MiB) does not fit the byte budget: 1 B of 4.0 MiB used".
  Once the byte budget is spent exactly, a request without a body is refused too. An interrupted
  open loop no longer counts the operations a stop cut as issued.
- **Quitting the app waits, shows it, and says what it left.** Stop and Quit used to quit at once
  and then freeze for up to 30 s. The app now waits up to 60 s in a dialog that shows what each
  job is doing, and past that names the job that was left and its `oprobe-run-…/` prefix.

#### Findings

- **Failures are named for what they are.** A run whose writes OpenDAL's `ThrottleLayer` refused
  (a `layers.throttle.burst` below the write size) has an `errors` finding that names the burst;
  9.2 had none and called the client the bound. The `errors` remedy stays the retry backoff when a
  few operations ran out of retries on the same transient failures the retries recovered. A
  handful of 429/503 is `throttling` at low confidence, never "random" `errors`. A 5xx whose
  response carries `access-control-allow-credentials`, or a failure on a key named
  `credentials.json`, is no longer `auth.no_credentials`.
- **A body that stalls is a hung request.** The stage was called `transfer` in one place and
  `body` in another, so body-stalled requests were never counted; it is `body` everywhere now
  (`--by stage` says so). A large download, downloads under a
  `bandwidth_cap`, and a slow upload through a kept HTTP client are not hung.
- **An open loop that fell behind is judged on evidence.** It no longer says "raise `-c`" unless
  the service answered as fast with every worker in flight; a steady overload says that one run
  cannot tell too few workers from a service at its capacity. An open loop in which more than 1 %
  of the scheduled arrivals never completed is stalled: the headline and the checks say so, with
  the run's own p99 as the lower bound, and no limit is needed. The p99 limit of 9.2, which no
  flag could set, is gone, and so are the docs that told you to set it.
- **The queueing form of `throttling` is advice.** It is fitted with one service time per storage
  API, judged against the client's own scheduling lag with the wait the model predicts (9.2: a
  1 ms mean that was biased by noise), and never made on a client-bound run. A cap moves the queue
  and shortens nothing, so its `next` shows the evidence and `prove` refuses it.
- **`repeated_reads` offers no proof `prove` would refuse.** When a whole-object cache does not
  fit the reads (ranges of large objects, or an object above 1 GiB), the remedy is advice and
  says why; the finding and `prove` share one sizing rule.
- **A healthy run's headline** says the load was not varied and how to vary it
  (`--set shape=ramp:…`) instead of "Inconclusive … prove sizes a change" above a `prove` that
  refused the run. The tail split counts an operation's own queue time. A default `large-objects`
  run no longer warns about a `chunk_size 0B` or reports a part size it did not write.

#### Prove

- **A proof is not improved by failing.** A changed operator whose operations fail more than the
  run allows, and more than the current operator's beyond chance, is `inconclusive` with a note,
  on either objective: the throttle gate's twin. 9.2 called `layers.timeout.io=200ms` "improved"
  on p99 for failing the slow operations. A pair in which a trial has no objective at all is no
  longer clamped into a ratio ("improved by 100 %"): it is not judged.
- **The ETA is learned, and corrected.** The estimate comes from the run being proved (what it
  took around its window, how long its last operations kept retrying, a cool-down per throttled
  trial), the first trial of each arm corrects it, and under `--max-duration` the plan says what
  the budget is *estimated* to fit. 9.2 printed "23–45 s" for a proof of 54 s, and "too few
  pairs to decide" before a proof that decided.
- **A cool-down never runs past the budget** (9.2: up to 5 s and a trial over).
- **A futility stop says what it gave up on,** and gives up only on a change the planned pairs
  could not have shown (9.2 looked for twice the noise floor). Secondary metrics use their own
  spread, not the objective's noise floor.
- **A p99 has a resolution.** The spread of the latencies around rank 0.99·n of a trial is a
  floor of the noise, and when they differ by more than 2× a note says "p99 sits on a cliff:
  lengthen the trial" (`trials[].p99_spread_ratio`, optional).
- **A rate limit is sized under the fitted rate:** a cap whose sizing trial sends more requests
  per second than the finding's fit is not chosen, even when its two seconds saw no throttle
  (9.2 chose it and then measured it `worse`).
- `--pairs` outside 3–12 is a usage error (9.2 clamped it silently) and, with `--trial`, is in
  `prove --help`. Notes are redacted where they enter the result. A prove with no pair offers no
  profile of the change; a prove of a run whose secrets were given by value says they were not
  stored.

#### Run files

- **A run file is bounded while it is decoded, and a run never writes one it cannot read.** A
  segment's columns are capped as they are deserialised (65 536 entries a column), so a crafted
  segment repeating `[0,{}],` no longer expands some forty times before the row budget is
  charged; a segment may hold 64 MiB of JSON (was 256 MiB; real ones are 2 to 7 MiB). The writers
  keep to the same limits, and a streamed run stops keeping rows before the file passes what a
  reader takes, with a warning in the report. Failed and throttled operations are kept in full
  for twice `max_requests`, then thinned with their weight recorded: 9.2 kept them all, so a long
  run against a failing target saved a file it then refused.
- **A time range of an open-loop run counts its missed arrivals** (`missed_arrivals_count`), and
  its percentiles are marked "at least" (`≥`, `latency_at_least`).

#### The embedded layer and privacy

- **No request waits for the layer, and the layer survives its runtime.** The lookup of a new
  connection's socket runs beside the requests; 9.2 awaited it at the response headers, so a busy
  blocking pool held cold responses back. A descriptor scan dropped by a runtime that shuts down
  gives its queue back: 9.2 left the finder busy for ever, and an operator shared across runtimes
  hung on its next new connection.
- **Credentials are removed from any text, not only from URLs**: from a query with no URL around
  it, a fragment (`#access_token=…`), a percent-encoded URL in a value and a quoted
  `Authorization` header; a password holding `/`, `?` or `#` is removed whole; `temp_url_sig`,
  `*_sig`, `upload_id` (a GCS resumable session), `jwt` and `hmac` are secret. Listing cursors
  (`continuation-token`, `pageToken`, `start_key`, …) are not.
- **A kept HTTP client is "not observed", not "100 % reused".** With
  `Config::keep_http_transport`, reuse counts only where the connection was observed; the file's
  `service` says `"http_transport": "installed"`; `oprobe show` and the app print
  `dials not observed · reuse not observed`.
- **Retransmits are charged to the upload that retransmitted**, not to the small GET that ended
  beside it. A response OpenDAL cannot use (a `Content-Encoding` that does not parse) is a failed
  request in the trace. OpenTelemetry stage points carry their own operator's labels when one
  layer is cloned onto several operators. Connection ids number a client's connections in dial
  order, so the Connections section counts one set.

#### Operator and the app

- **No cache that fetches huge objects whole**, and `docs/operator.md` documents what
  `FoyerLayer` costs (a whole-object fetch on a ranged read, a `HEAD` per miss, write-through
  buffering) and a known OpenDAL issue: a stale read after a write on a versioned bucket.
  A `layers.throttle.burst` below `write.chunk` is refused.
- **The whole operator as Rust.** The prove result's `diff` carries `operator_rust` (optional),
  code that compiles as written, and "Copy Rust" in the app copies it when no edit is pending.
- **A menu shortcut is no longer lost to a rebuilt menu bar.** The bar was rebuilt on every
  selection change; it is rebuilt only when an item changes.

### Changed

- **Lab defaults sit well inside their limits**, so the cap that fits is the same on every
  machine: `lab://parquet` 6 workers (was 8), `lab://demo` 16 (was 28), `lab://throttle` 64 (was
  48), and `lab://ratelimit` is 100 requests/s at 12 ms (was 300 at 5 ms). The convergence tests
  run every scenario once; 9.2's retried until one run passed.
- **Binary size has no hard target.** It must not cost usability or function; CI still reports it.
- Papercuts: `oprobe lab --bind` on a busy port is a usage error with a hint; an unreachable proxy
  is named instead of the endpoint; an interrupted run says "interrupted", whatever stopped it;
  `show --rm X X` removes X once; `show --list` cuts a long change; `show FILE` of an
  `oprobe run -o json` document says what it is; the `r2://` examples in the docs run as written.

### Removed

- **Compatibility with older versions and their data.** oprobe reads what its own version wrote:
  a prove result without `pairs_max_count` (9.1) is refused as unreadable, and the fallbacks for
  reports before 6.3 are gone. Also removed: the stage name `transfer` (it is `body`), the p99
  limit remnants (`sla.p99_ms` in a config and in the report), the hidden `prove --budget`
  spelling of `--max-duration`, and the 5.x preset names (`parquet`, `small`, `mixed`, …).
  `oprobe-trace`'s API and the CLI and JSON output stay stable across 9.x.

### Known issues

- A steady overloaded open loop cannot tell too few workers from a saturated service: only a run
  that varied its load can.
- A stop that arrives after the window (during verification or cleanup) still marks a complete
  run interrupted.
- A menu shortcut typed across a change that rebuilds the menu bar (a dialog, a run starting, a
  page switch) can still be lost: nsh 0.7 gives menu items new ids on each rebuild.
- The limits OpenDAL sets remain: an HTTP permit wait counts in `timeout.io`, and multipart
  uploads cannot be listed.

## v9.2.0 — 2026-11-26

9.2 is a hardening release on 9.1: what oprobe does to a target, what it reads from an untrusted
file, what `prove` may claim, what the embedded layer does to its host, and what the generated
code is worth when pasted. It adds no command and no flag, and every v9 file of 9.1 still reads
(`oprobe.trace/9`, `oprobe.run/7`, `oprobe.report/7`, `oprobe.prove/9`, `oprobe.events/9`,
`oprobe.operator/6`).

### Fixed

#### Target safety and untrusted input

- **Budgets hold on the wire.** `--max-requests` and `--max-bytes` are enforced request by request
  and chunk by chunk, not when an operation has finished: every HTTP request sent to the target
  before cleanup counts as it is sent (retries, the preflight and the dataset upload included,
  which 9.1 did not count), the request after the budget is never sent, a request body that does
  not fit is not sent, and a download stops at the chunk that crosses the byte budget. A spent
  budget cuts what is in flight instead of waiting for it. 9.1 let one large multipart write or a
  retry storm run far past the budget. Cleanup is never counted and never refused; exit 4 and the
  saved partial run are unchanged.
- **A stopped run leaves no multipart upload.** A failed, timed-out, cancelled or budget-stopped
  write or dataset upload aborts its multipart upload (9.1 dropped the writer, leaving billed
  parts no object listing shows), also when the operation was dropped half-way. Ctrl-C now cuts
  the requests in flight instead of draining them, and SIGTERM and SIGHUP stop a command the same
  way (exit 130) instead of killing it with its test data in place. An upload that cannot be
  aborted is named in the cleanup error.
- **Presigned signatures and tokens never leave.** URLs lose `X-Amz-Signature`,
  `X-Amz-Credential`, `X-Amz-Security-Token`, `Signature`, `AWSAccessKeyId`, an Azure SAS's `sig`,
  `X-Goog-*`, `x-oss-*`, `q-signature`, `access_token`, … (any case) wherever they appear: in the
  errors `oprobe-trace` records and the ones its client returns, in `.oprobe` files, reports,
  error output, warnings and log events. 9.1 removed only `user:password@` from error text and
  quoted the request URL whole in transport errors.
- **A run file is read as untrusted input.** A block's declared length is no longer allocated
  before its bytes arrive (9.1 took up to 1 GiB for a 60-byte file); a file may hold blocks of at
  most 256 MiB, decompress to at most 4 GiB and its rows may take at most 4 GiB of memory, so a
  zstd bomb or a segment that names one long string in every row is refused with
  `usage.invalid_argument` and a hint instead of exhausting memory. Names found in a file are no
  longer leaked for the life of the process (the app opens many files). Every 9.1 run file still
  loads.
- **Large conditional and metadata writes write their size.** The payload pool is sized from
  every writing operation; 9.1 cut these two kinds to about 1 MiB without a word.

#### The operator: generated code, layer order, cache

- **Generated Rust compiles, and never overwrites your credentials.** The whole-operator Rust is
  now a complete `build_operator()` (plus `reader()` / `writer()` for the `[read]` / `[write]`
  options) instead of statements that used an unbound `path` and passed `&str` options to
  `Operator::via_iter`. A secret option is left out with a comment instead of a `"<redacted>"`
  literal that replaced the credential your program loads itself; a `${NAME}` reference is read
  with `std::env::var`. `http.version = auto` with a custom client emits `.http1_only()`, as
  measured. The output for 24 operators is checked in under `crates/oprobe-core/tests/codegen/`
  and compiled against the workspace's OpenDAL, foyer and reqwest on every test build.
- **A sound layer order.** The stack is now `cache → retry → throttle → concurrent_limit →
  tail_cut → timeout → service` (was `cache → retry → tail_cut → timeout → concurrent_limit →
  throttle`): a throttled write no longer waits with an operation permit held or runs into the io
  timeout, and a call that queues for an operation permit is no longer timed out or tail-cut
  while it queues. The measured operator and the generated Rust are built from the same list.
  `layers.tail_cut.max_deadline` defaults to the shorter of `timeout.op` and `timeout.io` (was
  `timeout.op`, a ceiling the 10 s io timeout made unreachable) and never below `min_deadline`
  (OpenDAL panicked on it). The HTTP permit wait stays inside the timers by OpenDAL's design;
  `docs/operator.md` says so.
- **`layers.cache.memory` admits what it is sized for.** The cache was split in 8 shards and
  admitted only objects up to an eighth of the budget, so a cache `prove` sized for large
  objects could hold none of them, and OpenDAL fetched such an object whole on every read. The
  cache now has one shard and admits any object no larger than `memory`; `FoyerLayer` gets the
  same size limit, so larger objects are read through; `prove` sizes the budget with the same
  rule and never below the largest object the run read. The generated Rust builds the same
  cache.

#### Prove and the service-level check

- **A proof's verdict holds its 5 %.** The A/B pairs now run in a balanced order (blocks of one
  `AB` and one `BA`, drawn from the run's seed), the estimate cancels an effect of the order
  itself, and the verdict, the interval and the convergence chart share one sequential boundary
  calibrated for the planned pairs: whenever a proof stops, it calls a change that is none in
  fewer than 5 % of proofs. 9.1 drew each pair's order alone and let an unadjusted interval
  decide: when the second trial of a pair ran better or worse by several times the noise, up
  to one proof in four called that a change. Early looks now need clearer evidence, so a proof
  may take one more pair. The result names its plan (`pairs_max_count`, optional;
  `oprobe.prove/9` files of 9.1 still read).
- **A throttled trial no longer poisons the next.** After a trial that ended throttled, `prove`
  cools down (the longest `Retry-After` it saw, at least twice the trial warm-up, at most 5 s)
  before the next trial; the wait counts in `--max-duration` and is noted once.
- **`lab://throttle` defaults to 48 workers** (was 32). A burst rejected 24 of 32 workers, about
  1 % of a trial's operations: on a fast machine the baseline's p99 fell on either side of the
  backoff from one trial to the next, and the default prove could not decide. A burst now
  rejects 40, above 1 % at any speed the lab serves.
- **A p99 limit cannot be passed by a stalled open loop.** Arrivals of a `--rate` run that never
  completed have no latency, only the time they had waited; the limit is now checked against the
  worst they allow: breached when more than 1 % of the scheduled arrivals never completed ("p99
  is at least …"), and otherwise judged with each of them counted as slower than every completed
  operation. 9.1 checked completed operations only.

#### The trace layer

- **`oprobe-trace` charges a connection to the request that dialed it.** On a shared HTTP/2
  connection the DNS, TCP and TLS time went to whichever request was answered first; it now goes
  to the request that started the dial, and a request that waited for another's dial shows the
  wait as queue time. A dial its request did not use is a connection nobody waited for: counted
  once, charged to no request.
- **TCP retransmits are charged exactly once.** The retransmits of a connection shared by
  concurrent HTTP/2 streams are split among the requests in flight when the kernel counter is
  read; `detail.retrans_count` adds up to the connection's count (9.1 charged them to whichever
  request ended next and could count some twice).
- **No descriptor scans on runtime threads.** The socket of a new connection is found on the
  blocking pool, one scan for every connection dialed meanwhile, and the connection is handed
  over without waiting for it; 9.1 scanned `/proc/self/fd` on a Tokio worker for every
  connection, inside the dial.
- **`http.client.request.duration` is one observation per HTTP request** with standard attributes
  only (`http.request.method`, `server.address`, `server.port`, `http.response.status_code`,
  `network.protocol.version`, `error.type`). The stages moved to
  `oprobe.http.client.request.stage.duration` (`oprobe.stage`); 9.1 recorded every request up to
  seven times into the standard metric, and in-process `memory`/`fs` calls with it.

#### Findings and the workbench

- **A saturated uplink is a `bandwidth_cap`.** The shared-cap model is fitted on request bodies
  as on response bodies; slow uploads over one capped link name `layers.throttle.bandwidth`
  instead of reading as `hung_requests`.
- **A service that queues instead of rejecting is found.** When the time to first byte grows
  with the requests in flight, in a run that varied them at least twofold, the run reports
  `throttling` (a warning, `layers.concurrent_limit.http`) with no 429/503, provided the
  requests waited a millisecond or more on average (less is the client's own scheduling).
  9.1 fitted the model and no finding read it.
- **Run Again repeats the run.** The app rebuilt a run from New Run's five fields and lost its
  open-loop rate, dataset, seed, key popularity and operator options. It now replays the run's
  spec; for a real target New Run shows "Runs again as" with the command it keeps, and a field
  changed there changes only that. The command a profile prints names an added layer's values
  (`--set layers.concurrent_limit.http=12`) instead of `layers.NAME=on`, which could fail or mean
  the layer's defaults.
- **A time range sorts its rows once.** Every quantile, the distribution and the slowest
  operations of a range, a verb or an API come from one order (9.1 sorted the rows for each); the
  numbers are the same.

### Changed

- **`oprobe-trace` can keep your HTTP client.** `Config::keep_http_transport(true)` wraps the
  transport installed on the operator (your client, and any HTTP concurrency limit beneath the
  layer) instead of replacing it; requests are then observed from outside (no DNS/TCP/TLS split,
  no connection statistics). The default still installs the instrumented client, and the docs now
  say what that replaces and where the layer must go (`docs/embedding.md`, "Where the layer
  goes"); `format!("{layer:?}")` names which one a layer does.
- **`oprobe-trace` builds with Rust 1.91**, OpenDAL 0.59's own minimum (the workbench still needs
  1.97 for nsh); CI checks it.
- **A smaller terminal build.** The SVG renderer (resvg and its font stack, 30 crates) is built
  for native windows only (`--features gui`); the terminal app draws glyphs. The binary crate
  drops ten dependencies it did not use.
- **Tests.** The app's tests run one at a time under nextest as they do under `cargo test`, wait
  for the opened run before pressing a menu shortcut (a shortcut pressed across the menu's
  rebuild was lost, and the test timed out on a loaded runner, macOS first), and the Ctrl-C test
  waits for the run to measure instead of sleeping. The parquet proof runs six workers, which
  reach the lab's limit of 24 requests in flight without crossing it: with the default eight,
  workers scanning in step crossed it on macOS CI and the proof was inconclusive over
  `--max-throttle` (the test that failed on `main`).

### Known issues

- An HTTP permit of `layers.concurrent_limit.http` is taken inside the transport, so its wait
  counts in `timeout.io` and in the tail-cut deadline (OpenDAL's design).
- OpenDAL cannot list multipart uploads: an upload whose `CreateMultipartUpload` answer was lost
  to a timeout cannot be aborted, and cleanup cannot sweep for leftovers.
- With `keep_http_transport`, records carry no connection identity (reuse reads as 100 %).
- A run's default check (error rate, no p99 limit) still passes a stalled open loop; set a p99
  limit to judge it.
- A steady closed loop never yields the queueing finding: the model needs a run whose load varied.

## v9.1.0 — 2026-11-25

9.1 fixes the bugs found in a deep review of 9.0 (several could lose data or report wrong numbers),
moves the app to nsh 0.7.0, and makes the GUI and the terminal UI show everything a run measured.
It adds no command and no flag. The plan is `docs/design/v9.1-review.md`.

### Fixed

- **Saving never overwrites the wrong file.** `prove --save`, the app's Save and Save as… share one
  entry point. It patches the same service's `op.toml` or `[operators.NAME]` in place, writes a new
  file clean (`${ENV}` references kept, secret values — including ones given as edits — left
  out), and refuses any other existing file, a config file entry of another service included.
  9.0 could overwrite `config.toml` with an operator.
- **A proof is never lost.** `--save` is checked before the trials, and the prove result is stored
  before the save; a failing save is a note. A prove that ends early (Ctrl-C, an error, a closed
  app) deletes its trial runs; Ctrl-C between trials now exits 130 as interrupted.
- **`layers.cache.memory` is bytes.** Entries are weighed by their size (9.0 counted entries).
- **503 ServiceUnavailable counts as throttling**, in the trace layer and in findings.
- **Embedded traces have a full timeline**: new connections and requests in flight per interval
  (always 0 in 9.0 without the CLI's probe).
- **Ranges and listings tell the truth.** A trace without rows refuses `--since/--until/--by`
  instead of inventing ranges from slow-operation rows; a range counts failures when they started;
  list pages count successful answers only; `show --rm` hints never name an unrelated run.
- **Clear errors for files that are not runs**, for zstd damage and for JSON that is another
  oprobe output; `run.interrupted` has its own docs link and retryability.
- **The capacity bracket** needs three arrivals at a level; one arrival never ends it.
- **Open-loop runs** stamp operations when they start, so a backlog no longer piles every operation
  into the first second; the lateness stays in the latency as queue time.
- **`next` proves what it can.** It carries the objective (`--objective p99` for throttling and
  rate limits) and the run's own workload; findings whose remedy is not a layer point at
  `show RUN --detail`, and `prove` refuses them with a hint.

### Changed

- **Prove method.** The noise floor estimates each side's variance from its own trials
  (σA² + σB²), trial order within a pair is drawn from the run's seed, and the sizing search
  climbs and bisects correctly. `lab://throttle` defaults to 32 workers so its default prove
  decides.
- **The app runs on nsh 0.7.0**: window model v2, quit when the last window closes, reopen,
  "Copied" only when the clipboard took it, accessibility hints and busy states on Run, Prove
  and Save. The window position saved by 9.0 is not carried over.
- **The terminal UI scrolls** with PageUp/PageDown, Space, Home/End and j/k; bars are never
  blank; axis and rule labels no longer collide; long labels wrap.
- **The GUI and TUI show what was measured**: integrity and SLA checks, every error status and
  errors/throttled per API, the slowest 1 % stage split, capacity with ceiling rules, max and
  p99.9 latency, missed arrivals, the open-loop target and schedule, a traffic line (remotes,
  bytes, amplification), the prove's sizing sweep, notes and environment, five slowest
  operations, and a verb filter on the heatmap and the distribution. Charts that repeat another
  are gone; CPU has its own chart when the client was saturated.
- Run ids use 64 random start values per millisecond; events are `oprobe.events/9`.
- The trace layer keeps the per-interval in-flight peak off its aggregate lock.

### Removed

- `schemas/compare.json` (a comparison is part of `run.json`).
- `oprobe-trace` OpenTelemetry metrics `oprobe.operation.duration` and `oprobe.cache.lookups`.
- The app's display of the `cdn_pop`, `age`, `storage_class` and `encryption` headers (they stay
  in the rows and JSON). `lab --max-store-size` is hidden from `--help`.

### Known issues

- Two processes that create a run in the same millisecond can pick the same id (1 in 64).
- The suggested next `run` command does not carry the run's budget flags.
- An open-loop operation's waterfall shows its queue time after its requests.
- With sampled rows, TCP connection counts cover the kept rows only.

## v9.0.0 — 2026-11-25

9.0 establishes a clean-slate, lossless observability and data contract (`oprobe.trace/9`,
`oprobe.report/7`, `oprobe.run/7`, `oprobe.prove/9`), eliminates concurrency races across cache
instrumentation, TCP upload probes and lab store quotas, delivers comment-preserving `op.toml` /
`config.toml` round-trips, and polishes the native desktop and terminal TUI experience without
adding new commands or configuration concepts.

### Breaking

- **Clean-slate v9 formats and schemas (`https://github.com/hxddh/oprobe/schemas/9/`).**
  - `oprobe-trace` writes and reads `oprobe.trace/9`; `oprobe` writes and reads `oprobe.report/7`,
    `oprobe.run/7` and `oprobe.prove/9`. Pre-v9 files and legacy serde field aliases are no longer
    read.
  - `ReqRow.api` is strongly typed as `Api` (with `service_op` when custom); `OpRow` carries its
    exact Horvitz-Thompson stratum `weight`; `SlowOp` records `bytes`; `ServiceRecord` records
    client posture (`http_version`, `keep_alive`, `max_inflight_count`); `ProveOutput` carries
    `schema` and `operator` so `.prove.json` documents are self-contained.
  - Removed unwired `ReqDetail.{stream_wait_us, flow_stall_us}` fields and redundant
    `RunInfo.interrupted` / `RunSummary.interrupted` flags (`run.partial` is the single source of
    truth).

### Added

- **Registered JSON Schemas for every command output.** Added `schemas/compare.json`,
  `schemas/removed.json` and `schemas/lab.json` alongside the updated v9 schema suite.
- **Complete OpenTelemetry coverage in `oprobe-trace` (`otel` feature).** `OtelExporter` now emits
  `oprobe.operation.duration` and `oprobe.cache.lookups` in addition to per-stage HTTP request
  durations.
- **Read-only prefix support in the app's New Run dialog.** Added an optional **Existing prefix**
  field (`--existing`, automatically enabling read-only mode) and preserved `--existing` and
  `--set` overrides across **Run Again**.
- **Comment-preserving TOML patching (`toml_edit`).** `prove --save` and the app's **Save to
  `op.toml`** / **Save as `op.toml`…** patch existing `op.toml` and `config.toml` tables in place,
  preserving comments, whitespace, `${ENV}` placeholders and unredacted credentials.

### Fixed

- **Lossless sampling and stage/slice accuracy.** `OpSampler` records exact per-stratum weights so
  tail-pinned slow/failed operations never distort sampled range views, `--by` groupings or stage
  breakdowns; `QueueStampLayer` stamps HTTP concurrency queue wait before `ConcurrentLimitLayer`;
  `ListView` counts paginated `ListObjects` calls accurately; `WritePathView` attributes multipart
  uploads across custom chunk sizes; `404` checks and `TailCutLayer` hedges no longer inflate
  remote/API error counts or invalidate production traces.
- **Race-free `CacheObserveLayer`, retry attribution and wire fidelity.** Replaced zero-request
  cache heuristics with per-lookup task-local probes (covering `stat`, concurrent lookups and early
  reader drops without double-counting), fixed retry state reset after successful attempts,
  serialized concurrent TCP kernel upload probes per connection, tracked recent HTTP/2 stream ends
  for accurate `streams_count`, and marked truncated chunked/compressed responses `aborted`.
- **Instant `prove` cancellation, isolated warm `TailCutLayer` state and `FoyerLayer` sizing.**
  User cancellation (`Ctrl+C` / UI Stop) exits immediately as `RunInterrupted` instead of saving an
  inconclusive proof; baseline and candidate `TailCutLayer` instances are isolated by full
  `OperatorSpec`; `repeated_reads` sizes `FoyerLayer` with an `8 × object_size` shard floor and
  sampling scale-up.
- **Compilable OpenDAL 0.59 `to_rust` snippets.** Emits `use` imports in canonical layer order,
  installs `with_context(ReqwestTransport)` before `reader_with`/`writer_with`, honours
  `http.{proxy, ca_cert, insecure}`, and routes `webdav://` and relative `fs://` paths through
  `Operator::via_iter`.
- **Built-in lab concurrency & S3 fidelity.** `StoreUsage` reserves in-flight upload, multipart
  merge and `CopyObject` bytes atomically via CAS without leaking quota on throttled or aborted
  requests; batch-delete XML unescapes entities in a single pass (preserving `+` and `%2B` keys);
  `CopyObjectResult` formats RFC 3339 `LastModified`; `LabServer` checks loopback bind safety
  before opening the socket.
- **Native GUI & `80×24` TUI polish.** Fixed TUI chart focus wiping Braille canvases, added
  bidirectional `Shift+←/→` range selection and keyboard-focusable waterfall bars, eliminated
  Operator input backspace snap-back, streamed live `prove` A/B trials without 100 ms snapshot
  churn, supported standalone `.prove.json` files without local `.oprobe` runs, synced OS menu
  language switches immediately, and guarded async run/compare loads with monotonic sequence IDs.

## v8.0.0 — 2026-11-24

8.0 advances embedded and live wire observability (`oprobe.trace/8`), closes OpenDAL 0.59 Rust
code generation and engine measurement gaps, streamlines side-by-side CLI comparisons and
`prove --save`, and polishes the native desktop and terminal TUI experience without adding a
single new CLI command or configuration concept.

### Breaking

- **`oprobe-trace` writes `oprobe.trace/8`.** `oprobe show` and the app continue to open
  `oprobe.trace/7`, `oprobe.trace/6` and `oprobe.run/6` files seamlessly.

### Added

- **End-to-end wire & layer observability (`oprobe.trace/8`).**
  - `Handle::cache_layer` (`CacheObserveLayer`) wraps `FoyerLayer` to record exact cache hits,
    misses and bytes served from memory (`bytes.cache_hits_count`, `bytes.cache_misses_count`,
    `CacheView`).
  - Composable `ConcurrentLimitLayer` HTTP semaphore wait attribution (`timing.queue_us`) when
    layered above `TraceLayer` / `TraceContextLayer`.
  - HTTP/2 concurrent stream tracking (`h2_streams` peak & open streams) and coalesced connection
    dial wait (`dial_wait_us`).
  - Upload kernel-buffer drain vs server acknowledgement timing (`send_buffered_us`,
    `upload_acked_us`), explicit `TailCutLayer` cut attribution (`tail_cut`, `tail_cuts_count`)
    and cancelled-request tracking (`aborted`).
  - Multi-cloud response headers (`cdn_pop`, `age_s`, `storage_class`, `encryption`, Azure
    `x-ms-retry-after-ms`), `503 SlowDown` vs `503 ServiceUnavailable`/`InternalError`
    classification, `WritePathView` multipart straggler skew & `CompleteMultipartUpload` p99, and
    `ListView` pagination depth (`pages/list`).
  - Race-free per-connection kernel TCP statistics (`TcpProbe` owned per connection across
    concurrent HTTP/2 streams on Linux and macOS, plus `WSAIoctl(SIO_TCP_INFO)` support for owned
    sockets on Windows).
- **Concise CLI workflows.**
  - `oprobe show <A> <B> […]` compares stored runs, `.oprobe` files or production traces side by
    side (`-o text`, `-o json` matching `schemas/run.json`, `--detail` for per-API comparison).
  - `oprobe prove --save <FILE|OPERATOR>` atomically writes proven improvements back to an
    `op.toml` file or `[operators.NAME]` in `config.toml`; `show` resolves `last-prove`,
    `.prove.json` files and unambiguous prove ID prefixes.
  - Multi-cloud paste-and-run URL recognition for Alibaba Cloud OSS, Tencent COS, Huawei OBS,
    Volcengine TOS, Cloudflare R2 and Backblaze B2, plus `~/.aws/config` profile `region` and
    `AZURE_STORAGE_ACCOUNT_NAME` discovery.
  - Workload-aware `oprobe run` reproduction hints (`--preset list-stat|range-reads|large-objects`)
    on production traces, and `oprobe lab --allow-remote` / `--max-store-size`.
- **Native app & terminal TUI polish (`nsh 0.6.1`).**
  - Stored proves (`<id>.prove.json`) reload in the Operator view across run switches and app
    restarts, with **Compare A/B trials** and **Save as `op.toml`…**.
  - Full terminal clipboard support (`TermClipboard`: OSC-52 with `tmux` passthrough, OS clipboard
    tools and in-memory fallback), resizable sidebar and full keyboard shortcut parity in TUI.
  - Overlay scrollbars (`ScrollbarTheme`), horizontal scrolling on wide Compare tables, keyboard
    range selection (`←` / `→` / `Shift+←/→` / `Enter`) on timeline charts, single-instance
    file wakeup (`next_second_instance`), and smart multi-file drag-and-drop / open (`op.toml`,
    `.prove.json`, multiple `.oprobe` files → Compare).

### Fixed

- **Compilable OpenDAL 0.59 `to_rust` codegen.** Alias schemes (`gs://`, `r2://`, `lab://`) and
  `[options]` now emit `Operator::via_iter` with canonical OpenDAL schemes and required
  `HttpTransporter` / `OperationContext` / `ReqwestTransport` imports.
- **`OpKind::Write` chunk & concurrency.** Direct `write` operations now apply `write.chunk` and
  `write.concurrent` via `writer_with`, and record `"write.multipart"` when multipart uploads occur.
- **Finding & `prove` accuracy.** Unshadowed `small_ranges` `read.gap` sizing (`4 KiB .. 32 MiB`),
  refused `bandwidth_cap` layer proofs cleanly on read-only workloads, and preserved `.oprobe`
  filenames with dots when writing `.tmp` files.
- **Built-in lab fidelity.** Omitted illegal `connection: close` headers on HTTP/2 responses and
  deduplicated `CommonPrefixes` across paginated `ListObjectsV2` delimiter responses.
- **UI responsiveness & state safety.** Prevented 100 ms menu rebuilds during live jobs, isolated
  reactive effects outside language-switch rebuilds, synced worker-thread `i18n` atomically, seeded
  `http = 32` when toggling `layers.concurrent_limit` on, and routed non-lab **Run Again** through
  plan review.

## v7.2.0 — 2026-11-24

7.2 sharpens measurement accuracy, OpenDAL 0.59 code generation, `oprobe-trace` embedding safety,
and the `prove` → `op.toml` loop without adding commands or configuration concepts.

### Added

- **Save to `op.toml` in the app.** When a run came from an `op.toml` file, **Save to op.toml** in
  the Operator view writes a proven change back to that file atomically, preserving unedited
  options, `${ENV}` placeholders and relative paths.

### Changed

- **Faster `prove` on `tail_cut` remedies.** Candidate trials of one proof now share a warmed
  `TailCutLayer` once its initial 10 s blind window has rolled over, cutting `prove` wall time on
  `tail_stragglers` by more than half while keeping baseline and candidate warm-ups matched.

### Fixed

- **OpenDAL 0.59 HTTP Rust diffs.** `http.*` changes now emit `ReqwestTransport` installed via
  `OperationContext::with_http_transport` instead of the removed `HttpClient::with` / `HttpFetch`
  APIs, and `http.version = "h2"` uses `.http2_prior_knowledge()` only on plain `http://` (`h2c`)
  endpoints so HTTPS endpoints keep TLS ALPN negotiation.
- **Peak in-flight count under `layers.concurrent_limit.http`.** `FidelityTransport` now counts a
  request as in flight only after acquiring its concurrency permit (and decrements before releasing
  it), so `peak_inflight_requests_count` and the timeline reflect wire concurrency rather than
  workers waiting in the client queue.
- **In-process `copy` and `rename` requests.** `InProcessObserveLayer` (`fs://`, `memory://`) now
  records `CopyObject` requests for `copy` and `rename`, fixing stage attribution (`client_pct` was
  100 %) and enforcing `--max-requests` / `--max-bytes` budgets on copy workloads.
- **`oprobe-trace` composition and multi-operator metrics.** `OpStream::read` keeps the operation
  scope active so mid-stream retries link to their operation when `RetryLayer` sits inside
  `TraceLayer`; cloning `oprobe_trace::otel::config(&meter)` across several operators gives each
  its own `scheme`, `namespace` and `root` attributes.
- **Relative `http.ca_cert` paths and S3 region detection.** `OperatorSpec::load` resolves relative
  `http.ca_cert` paths against the `op.toml` file's directory, unreadable or malformed CA bundles
  fail as `config.invalid` (exit 2) instead of `internal`, and `detect_s3_region` honours explicit
  `http.proxy`, `http.ca_cert` and `http.insecure` settings.
- **Custom endpoint hints in production traces.** `custom_endpoint` now recognises dual-stack,
  multi-node private clusters and CGNAT/Tailscale (`100.64.0.0/10`) addresses.
- Removed redundant `package.homepage` manifest keys that warned under Cargo 1.97+.

## v7.1.0 — 2026-11-24

7.1 is the release planned in `docs/design/v7.1-review.md`: the bugs a bug hunt across every lab
scenario found, remedies that prove, and an app that shows every signal honestly. Everything is
additive (JSON fields, schemas).

### Fixed

- **The `errors` remedy proved worse.** For transient failures that retries recover, it is now
  `layers.retry.min_delay`, sized by `prove` (from 20 ms), with jitter: `lab://flaky` proves
  improved (several-fold goodput) instead of worse (−13 %). Network failures (connection resets)
  count in the finding; the flaky lab injects the rates it describes.
- **`run A B` ran a different workload per lab operator** while saying "the same workload": every
  operator now runs the first one's workload, and `differences` lists any that remains. The budget
  plan covers all of them.
- **`prove` judges throttling by what the change adds:** inconclusive only when the candidate is
  over `--max-throttle`, above the current operator by more than the limit, and beyond chance; a
  remedy that is not for throttling may keep the throttling the run already had.
- The text brief kept a partial run's `invalid_run` first, as the JSON does.
- `show PROVE_ID` shows a stored prove (as `prove` printed it); `show --list` lists proves within
  `-n` and says how many there are.
- A budget stop prints the runs that finished (text) or carries them with the error (JSON).
- Trace findings and prove hints name a concrete `oprobe run URL` (with its endpoint).
- `show FILE --by` on a file without request rows, and `--since` past the window, are refused
  with errors that name what is wrong; zero durations are refused.
- Dry-run plans count transfer time for in-process targets and print durations exactly; the prove
  ETA plans only the trials the budget fits.
- One failed request in a production trace is not an `errors` finding; open-loop runs whose
  arrivals queue name the workers, not the CPU; `bandwidth_cap` on reads is not a layer.
- Bytes on the wire are measured (they read 0); connections say how many were dialed and when;
  the kernel's smoothed RTT is shown next to the minimum RTT.
- The in-flight ceiling's bracket no longer rests on levels with fewer than 3 arrivals.
- Error docs links point at the installed version; a damaged run file is called damaged;
  requests whose connection was reset show under "no connection".

### Changed (the app and the profile)

- The timeline ends at the measured window (a drain interval no longer drops every chart to zero
  at the end).
- New charts: **problems per second** (retries, throttled responses, failed operations, on their
  own axis) and **throughput** over time.
- The latency distribution is a **tail plot** (share slower than, log–log, p50 / p99 / p99.9
  marked), also in the stragglers evidence and in Compare.
- The heatmap's slowest row is closed at the next step (stragglers at 260 ms no longer paint a
  band up to 1 s).
- Finding evidence has labels and units (zh and en); detail tables show share bars, size ranges,
  "first read / re-read", and drop empty columns; noise lines and all-zero legend entries are gone.
- Requests by API draws each API's p50 inside its p99.
- **Compare** adds p99.9, requests/s, failed operations, retries and throttled responses, p99 and
  requests over time, and a per-API table.

## v7.0.0 — 2026-11-23

7.0 is the release planned in `docs/design/v7-review.md`. Embedded traces now count operations,
not only HTTP requests; that is the one breaking change, and `oprobe.trace/6` files still open.
Everything else is additive: the report and run formats stay `oprobe.report/6` and
`oprobe.run/6`.

### Breaking

- **`oprobe-trace` records operations for every service** (it used to record only the requests
  of HTTP services). Each OpenDAL call is one operation linked to its requests (`stat`,
  `read.full` / `read.range`, `write` / `write.multipart`, `list`, `delete`, `copy`, …), so
  production traces have verbs, operation latency, the time breakdown, slow operations, hot keys
  and prefixes (hashed: the first path segment and a 48-bit hash, never the key), range sizes and
  over-read. Request counts are no longer labelled as operations.
- The trace format is `oprobe.trace/7`; `oprobe.trace/6` files still open (each request counts
  as one operation there, as before).
- `opentelemetry` 0.32 for the `otel` feature (the version OpenDAL 0.59's
  `opendal-layer-otelmetrics` uses, so both share one global meter). Metrics gain the attributes
  `scheme`, `namespace`, `root` and `operation`.

### Added

- `Handle::retry_notify()`: give it to OpenDAL's `RetryLayer::with_notify` and an embedded
  trace counts retries, their backoff and throttling, with every attempt of one call in one
  operation.
- `Handle::save_and_reset(path)`: save a window and start the next one, so hourly files are
  hourly profiles.
- **The profile shows every captured signal** (terminal, JSON and app):
  - a `resilience` line in KEY NUMBERS (retries, backoff, 429/503 and the longest Retry-After,
    the 5xx/4xx/network split, the top failure classes);
  - connections: TCP kernel stats (RTT, retransmits, window- and buffer-limited time), TLS
    resumption and HelloRetryRequests, cold start, and proxy CONNECT in the dial phases;
  - the write path: requested and effective part size, the service's limits, the parts uploaded;
  - request signals (HTTP/2 stream and flow-control waits, upload acknowledgement, cache status,
    region) in the waterfall and in `show --by stage`;
  - charts: throttled responses and failed operations per second next to retries; new
    connections and client CPU on the in-flight chart; the consumer's stall as its own waterfall
    segment; hot keys as bars of their share of throttling;
  - the same p50 / p99 in the terminal's and the app's API tables, per-verb MiB/s and throttled
    share, cold/warm slices, and slow operations' async call stacks in the app.
- Finer failure classes: `storage.condition_not_match` (412), `storage.conflict` (409),
  `storage.already_exists` and `storage.range_not_satisfied` (416), with OpenDAL's temporary /
  persistent bit on every failed request.
- Schemas for `run -o json` (`schemas/run.json`) and the `--dry-run` plans (`plan.json`,
  `prove-plan.json`).
- A pasted cloud address runs as is: `https://bucket.s3.region.amazonaws.com/x`, path-style S3,
  `storage.googleapis.com` and `*.blob.core.windows.net` become `s3://`, `gs://` and
  `azblob://` (a presigned query is dropped).
- `oprobe FILE.oprobe` (and a double click on a run file on Windows and Linux) opens the app on
  it; the `.desktop` entry and the MSI register the file type.
- Runs killed hard leave a pending marker; the next run against the same target removes what
  they left (only `oprobe-run-*` prefixes, never under `--read-only`).
- The app: Settings ▸ Your storage, Help ▸ Glossary of Terms, Help ▸ Docs for the installed
  version, and Show in Finder / Explorer / Files for a run. `show` ends with the run file's path.
- A glossary in `docs/concepts.md`, linked from every brief.

### Changed

- `prove`: a candidate that throttles over `--max-throttle`, and more than the current operator,
  is `inconclusive`, with a note.
- A run that cannot be judged (stopped early, too short) leads with `invalid_run`, suggests no
  `prove`, and `prove` refuses it. A partial run is **Review**, as documented.
- Budgets stop at the limit (`--max-requests 500` never sends 501); a run that spends exactly its
  budget is whole. `--dry-run` shows the budgets and warns when the plan would spend one.
- Errors state one plain cause first ("connection refused by 127.0.0.1:9999", "cannot resolve
  HOST", "credentials rejected by HOST (credentials from AWS_ACCESS_KEY_ID)"); the storage
  library's report is the JSON `detail`. A DNS failure is `net.dns`.
- Hints list only the services in this build; a known service that is not compiled in says so.
- The throttling headline leads with its cost (time in retry backoff); `prove` says "95 %
  interval"; the warmup warning names `--set warmup=…`.
- `lab://demo` throttles above 40 requests in flight (24 before), so the demo is about its
  stragglers and its remedy proves without throttling.
- Release notes list a package channel only when it was published.
- Dependencies: nsh 0.6.1, rustls-platform-verifier 0.7 (one copy, as reqwest uses), sha2 0.11,
  zstd 0.14, dirs 7, rcgen 0.14, reqsign (AWS role chains in profiles); unused webpki-roots and
  rustls-native-certs removed.

### Fixed

- A failed request's URL (with a presigned or SAS signature) is never recorded in a trace, and a
  refused web address is never echoed with its query.
- An embedded trace's memory stays bounded in a long-lived process, even with an operation left
  open; old intervals are merged.
- Slow operations' async call stacks are kept in stored runs.
- Hints no longer name `--endpoint` or `[targets.*]`.
- Output order is deterministic (the headline's APIs, confidence at a threshold).
- `s3-website-*` and FIPS hosts are not taken as regions.

## v6.3.0 — 2026-11-23

### Added

- **The timeline counts what it says** (`oprobe.report/6`, `oprobe.run/6`, `oprobe-trace`
  `TimelinePoint`; additive fields):
  - `goodput_ops_per_s` and `ok_ops_count`: successful operations per interval (`ops_per_s`
    stays the attempted rate, failures included);
  - `requests_count` / `requests_per_s` (every attempt, retries included) and `retries_count`,
    so rate limits show as requests per second;
  - `ops_count` (the operations behind an interval's quantiles) and `throttled_ops_count`;
  - `verbs`: per-verb counters per interval (operations, successes, failures, throttled
    responses, a latency sum and the heatmap rows), so a view can filter the timeline by verb.
  - The `interval` event carries `goodput_ops_per_s`, `requests_count` and `retries_count`.
- **The run's whole latency distribution** (`latency_histogram`: 20 bins per decade, every
  operation, never sampled) in the report, the run file and `oprobe-trace`'s `Snapshot`. The
  latency CDF is drawn from it when the trace rows are sampled.
- Core view model: `HeatmapView` (rows in 1-1.5-2-3-5-7 steps per decade when every row was kept,
  otherwise the report's 20 fixed rows), `TimelineView::for_verb` / `verbs`, goodput, requests,
  retries, p90 / p99.9 / max and per-interval operation counts on `TimelineView`, and
  `TimelineView::reliable(q)` / `min_ops_for(q)` (n ≥ 10 / (1 − q)) so renderers can mute
  quantiles of intervals with too few operations; `FindingView::remedy_line`;
  `Slice::throttle_share_ratio` for hot keys.
- `App::trash`, `App::restore` (`TrashedRuns`) and `App::configured_operators` in the service
  layer.
- Headless UI tests that run as macOS and as Windows: menus, shortcuts, Settings, alerts and
  their default button, dialog button order, the sidebar's keys, New Run's plan, and quitting
  during a run.

- **Brush and link in the app.** The timeline charts and the heatmap share one time cursor; a
  drag across any of them selects a time range, shaded on every time chart. With a range
  selected, the key numbers, the requests by API, the verbs, the latency distribution and the
  slowest operations are recomputed for it from the trace rows (sampled rows say so and are
  weighted). Escape, a double-click or **Clear** drops it.
- **`oprobe show RUN --since 3s --until 8s`**: the same range from the CLI (its goodput, latency
  quantiles, failures, requests, retries and throttling, where the time went, the verbs, the
  requests by API and the slowest operations; `-o json` adds a `range` object). With `--by`,
  only the range's requests are grouped.
- **Drill down in the app**, each on demand: a finding's **Show N examples** expands the
  waterfalls of its example operations; a click on a heatmap cell lists the slowest operations
  of that time bucket and latency row; a click on an API lists its slowest requests; a click on
  one of those opens its waterfall. Hovering a request in a waterfall also shows the provider's
  error code, `Retry-After`, rtt / min rtt / retransmits and `Server-Timing` when recorded.
- **A verb filter above the app's timeline** (All verbs, or one): goodput and latency follow it,
  and the distribution when no range is selected; requests and in-flight say "all verbs".
- The app's timeline gains a **Requests per second** chart with retries per second beside it.
- Every chart in the app has the Image role and a label that summarises it ("Goodput over 8 s,
  1.0k/s–1.1k/s").
- Core: `report::range` — `RangeView::of(run, since, until)` (also `view::RangeView`), the
  drill-down queries `ops_in` (a heatmap cell) and `slowest_requests` (an API), `view::examples`
  and `view::waterfall`, `LatencyCdf::for_verb`; `WaterfallRow` carries the wait before a retry,
  the provider's error code, `Retry-After`, rtt, min rtt, retransmits, `Server-Timing` and the
  request id.

### Changed

- `interval` events are sent once the next interval has also closed, so their requests and
  retries are final for operations shorter than an interval; `report.timeline` stays the final
  count. `show -o json` has a schema (`schemas/show.json`).
- **The demo proves.** `oprobe demo` then `oprobe prove last` (every default) proves its top
  finding `improved` on goodput; a convergence test runs exactly that.
  - Throttling's severity follows its cost, not its presence: critical when more operations
    fail out of retries than a run allows or when half the operation time is retry backoff, a
    warning when some fail or the backoff is a noticeable share, otherwise informational.
  - Within one severity, the costliest finding comes first (`time_cost_ratio`, a new evidence
    value of the throttle family and `tail_stragglers`).
- **One prove budget.** `--max-duration` is the wall-time budget of the whole proof; no trial
  starts that would not end within it. `--budget` still works as a hidden alias.
- **The ETA covers the whole proof.** `prove --dry-run` and the start of every prove print the
  number of trials (sizing, then the fewest to the most pairs) and the ETA of the whole proof.
  `prove --dry-run -o json` adds `proof` (trial counts, `eta_min_s`, `eta_max_s`).
- A tail-cut proof warms up only its candidate trials for 11.5 s; the baseline trials keep the
  short warmup.
- With no pair of trials, `prove` prints `not measured` and no diff (JSON: `inconclusive`,
  `pairs_count: 0`, a note).
- **One vocabulary**: verdict levels read OK, Review, Attention, Critical (JSON keeps `ok`,
  `review`, `attention`, `critical`); prove results read improved, worse, inconclusive; the runs
  of a proof are trials.
- **Output is never clipped.** `show` wraps long lines instead of cutting them, `show --list`
  prints whole targets and changes, and a word longer than the line stays whole.
- **Diffs show only what differs from the defaults**: the TOML of a changed layer no longer
  repeats its default fields (`retry = { jitter = true }`, not the whole table).
- **Errors lead with the provider's code**: `credentials rejected: InvalidAccessKeyId: …`. The
  raw error chain moves to the new `detail` field of the JSON error.
- `show --detail`: the timeline names its real interval (1 s, or 10 s after ten minutes), adds
  p99.9 and max, merges long runs into at most 60 rows, and labels errors and throttled as counts
  per row. A new **Spread** section shows the hottest keys, object sizes, prefixes and remotes.
- `oprobe lab` lists the app's six scenarios (`demo`, `throttle`, `stragglers`, `bandwidth`,
  `flaky`, `ratelimit`); an unknown name lists them. The other scenarios still run by name.
- The docs describe the prove interval as it is computed: Student's t on the paired log ratios,
  no narrower than the A/A noise floor, and Newcombe for shares.
- `docs/operator.md` recommends an `op.toml` path for your operator; `[operators.NAME]` in the
  config file still works.
- Core: `App::prove_finding` and `ProveRequest::for_finding` prove a finding's remedy, sized as
  the CLI sizes it.
- The timeline buckets events by **when they happened**: requests when sent, throttled responses
  when they arrived, retries when issued and failures when the operation ended (operations and
  their latency quantiles stay with the interval they started in). A 503 at +7 s is drawn at
  +7 s, not at the second its operation began. Events of operations draining after the window
  closed land in its last interval.
- `tail_stragglers` names every API with stragglers (its cause lists each API's share), not only
  the one with the largest gain; evidence gains `affected_apis_count`.
- Hot keys in the view model carry `throttle_share_ratio` (share of all throttling); the slices'
  `throttled_ratio` is the share of the slice's own requests, and is `None` for hot keys.
- **The app's Prove proves the finding, as the CLI does.** A finding's Prove (Operator) and
  **Prove this remedy** (Profile) pass the finding to `App::prove`, which sizes its remedy from
  the run like `oprobe prove RUN CODE`; the app no longer invents values (`concurrent_limit =
  16`, `timeout = 5s`, …). A value you change by hand is still proved as you set it.
- **One vocabulary in the app**: verdicts OK / Review / Attention / Critical (正常 / 值得一看 /
  需关注 / 严重), prove results improved / worse / inconclusive (有改善 / 变差 / 无定论), and
  trials (试验) instead of replays. Finding titles of 5.x codes are gone.
- **Delete moves runs to the trash, with Undo.** The app asks with the system's alert (Cancel is
  the default) and moves the runs to `<data>/trash/` (`App::trash`); **Undo** in the notice bar
  brings them back (`App::restore`). `oprobe show --rm` is unchanged.
- **Native platform behaviour**:
  - the sidebar shows the window's material (vibrancy on macOS, Mica on Windows 11; only the
    detail paints the background), is a keyboard listbox (↑/↓, Shift to extend, Home/End,
    type-select, Delete or ⌘⌫, Return) with listbox/option roles, selects the platform's way
    (accent or inactive grey on macOS, subtle fill with an accent pill on Windows and GNOME),
    outlines the row a context menu acts on, and can be resized;
  - Settings is a window of its own on macOS (changes apply at once) and a preferences dialog
    elsewhere, and shows the config file and the data directory;
  - Windows and Linux get a flat primary menu under its button, About oprobe, Quit (Ctrl+Q) or
    Exit, and full screen (F11); menu items with a system role are labelled in the app's
    language; menu shortcuts that a text field uses no longer fire while you type, and menu
    actions wait while a dialog is open;
  - quitting or closing the window during a run or a prove asks first (Stop and Quit / Cancel);
  - the sidebar, the page and (macOS, Windows) the window's placement are restored; control
    heights grow with the system's text size; the toolbar has each platform's height;
  - New Run focuses the operator field, takes Return anywhere, offers the workload as a pop-up
    and the lab's scenarios, configured operators (`[operators.NAME]`) and recent `op.toml`
    files in a Choose pop-up, and **plans a real target first** (`App::plan`: what it writes,
    reads and deletes, its ETA and budgets) before it offers Run;
  - Open Run File uses the system's open dialog filtered to `.oprobe` / `.json` and opens the
    file in place; files opened from Finder or Explorer open; a file dragged over the window
    outlines it;
  - a run or prove that ends in the background shows a notification and asks for attention;
    the notice bar is read out by screen readers; dialogs do not fade with reduced motion; the
    title in the toolbar no longer takes the title bar's double click; the detail is centred on
    wide windows.

- **Honest charts in the app.** Goodput is drawn from successful operations, with the attempted
  rate (failures included) as a faint labelled line behind it; the shading and the throttling
  evidence count throttled **responses** and say so; p50 / p99 / p99.9 of intervals with too few
  operations are drawn faint and dashed, and the readout says why (`n=12, too few for p99`); the
  heatmap uses the fine rows when every row was kept and has a colour key from the fewest to the
  most operations in a cell; the distribution comes from the run's histogram.
- **Compare stays neutral**: single-run deltas are no longer green or red; the note points to
  prove.
- The hottest keys' column reads **Share of throttling**; the other slices keep **Throttled**
  (the share of their own requests).
- (Tests) The app's plot tests now build `TimelineView`s; `the_timeline_shades_only_the_seconds_
  that_were_throttled` became `…_intervals_with_throttled_responses` (the band's label changed).

### Fixed

- `show --detail`'s Spread prints a hot key's share of all throttling (it printed `-`).
- A brushed time range (app, `show --since --until`) counts failures when they happened, as the
  timeline does; goodput stays the operations that started in it and succeeded.
- Restoring trashed runs refuses any folder but one `App::trash` made (no `..`); a trash that
  fails part-way puts back what it moved.
- `prove --budget` with `--max-duration` (both, as a 6.2 script might pass) takes the shorter
  instead of failing.
- `throttled_count` in the timeline (and `interval` events, `IntervalBlock`) counts throttled
  **responses**, as documented and charted; it counted throttled operations, so a run with 41
  throttled responses summed to 22.
- A rate limit under OpenDAL's default retry (`lab://ratelimit`) is diagnosed as `rate_limit`, not
  an in-flight limit: the service serving bursts of requests no cap of that size carries (request
  rate within 8 service times above 1.5× `c / S`) refutes the in-flight model.
- Findings weight sampled rows by the operations they stand for (`tail_stragglers`,
  `hung_requests`, `cold_connections`): the samplers always keep the slowest, failed and throttled
  operations, which over-weighed the tail. `tail_stragglers` takes the operation p50 / p99 from
  the exact summary.
- `repeated_reads` says its unit (requests saved per 1 000 successful read operations) and prints
  the same number as its evidence value; per-1 000 values print as whole numbers.
- `key_limit` (and any remedy that is not a layer) no longer prints its remedy twice in `show`.
- The fine heatmap leaves warmup operations out and starts at the step just below the fastest
  operation.
- The macOS menu bar is built again (Settings, New Run and the app's shortcuts): the sidebar's
  shortcut no longer panics there (`ctrl+cmd+s`).
- Contrast: white on the dark accent (now `#2a73d6`, 4.6:1), field and switch borders (3.3:1),
  and the warning and OK colours as small text (`#9a5c00`, `#16843f`).

### Removed

- The SLA surface of 5.x: `show` prints no SLA line, and `--set sla`, `max_error_rate`,
  `max_throttle_rate` and `p99_ms` are refused with an error. The report keeps its `sla` fields
  (always the defaults).
- Run labels from the help, the docs and `show --list` (the JSON field stays).
- Hints and warnings that named flags oprobe does not take (`--option`, `--anonymous`,
  `--ca-cert`, `--insecure`, `--proxy`, `oprobe init`, `--warmup`, `--microscope`); they name
  `--set` paths instead.

## v6.2.0 — 2026-11-23

### Changed

- **The app is a native window** ([design](docs/design/app-native.md)). The row of tabs and the
  bordered cards are gone:
  - a sidebar of runs grouped by operator, on the platform's sidebar material; select runs with a
    click, mod-click and shift-click, and two or more show Compare;
  - the title bar holds the toolbar: Profile/Operator, New Run, Run Again/Stop, and the main menu
    on Windows and Linux;
  - menus with the platform's shortcuts (the menu bar on macOS), and a context menu on runs;
  - New Run, Settings (the language) and Delete are dialogs;
  - progress shows on the Dock or taskbar; open a run file or drop it on the window;
  - control sizes follow each platform, headings are in sentence case, and Operator's settings
    are grouped.

### Added

- **Profile shows what the run measured, not only its verdict**:
  - requests by S3 API: count, status codes, TTFB p50 / p99, p99, bytes, reuse;
  - retries and failures: retries, backoff time, 429 / 503, the longest `Retry-After`, failure
    classes;
  - requests in flight and p99.9 on the timeline, and p99.9 among the key numbers;
  - **Details**: byte amplification, the hottest keys, object sizes, prefixes and server
    addresses;
  - **Run setup**: workload, load, dataset, mix, seed, client health, rows kept, and the command
    that runs it again;
  - a note up front when the numbers are less certain (a saturated client, a partial run, late
    arrivals, few operations).
- Evidence for more findings: hot keys (`key_limit`, `repeated_reads`) and byte amplification
  (`small_ranges`). Core view model: `SetupView`, `TrustView`, `ApiRow`, `RetryView`,
  `BytesView`, `SpreadView`.

### Fixed

- The request waterfall draws the wait before each retry. In a throttled run it was blank,
  though it was most of the time.
- Compare shows a change of a share (errors, throttled) in percentage points: from 0.08 % to
  0 % is −0.08 pp, not −100 %. It also notes that each column is a single run.
- Findings come before the stage split. The key numbers say what they are a share of (failed per
  operation, throttled per request) and how many operations were measured.

- `prove`: the noise floor is never below what a trial can resolve, `ln(1 + 1/ops)` for its
  fewest operations. A/A trials of a few dozen operations that happened to agree exactly let a
  one-operation difference read as a significant change (a `worse` verdict from rounding).

## v6.1.0 — 2026-11-23

### Added

- **The app draws its evidence.** Each finding carries the chart that shows it: the share throttled
  at each number of requests in flight with the fitted limit's interval (`throttling`,
  `key_limit`), throttled or failed operations per second (`rate_limit`, `errors`), bandwidth over
  time (`bandwidth_cap`), the latency distribution (`tail_stragglers`, `hung_requests`).
- **Prove is drawn as it converges**: each A/B pair's change, the running estimate with its 95 %
  interval, and the A/A noise floor around no change.
- Profile: the latency distribution (CDF) with p50 and p99 marked, the stage split of each verb,
  and the throttled and failed seconds shaded under the goodput timeline.
- Compare: goodput over time and the latency distributions of every run on one chart each.
- Core view model: `LatencyCdf`, `VerbView`, `ConcurrencyView`, `EvidenceChart`, and
  `prove::convergence` (the interval after each pair, the same computation as the verdict's).

### Fixed

- Linux: the window opens when the app starts from its desktop entry. GTK 4 unsets
  `DESKTOP_STARTUP_ID` and `XDG_ACTIVATION_TOKEN` before `main`, so the launch was taken for a
  script and the help was printed instead.

## v6.0.0 — 2026-11-22

Design [v6](docs/design/v6.md), from the review in [v6-review.md](docs/design/v6-review.md).
oprobe 6 is **a profiler for OpenDAL operators**: one workbench (the app and four CLI commands),
one layer (`oprobe-trace`) and one file (`.oprobe`). It is a deep cut, built around one loop.
Everything under **Changed** and **Removed** is breaking; 5.x run files are not read.

### The new model

- **The operator is the unit.** An OpenDAL `Operator` (a service, a layer stack, read/write and
  HTTP options) is given as a URL, an operator file (`op.toml`, `oprobe.operator/6`) or a
  configured name (`[operators.NAME]`). `OperatorSpec` replaces targets, knobs and client
  stacks; `--set PATH=VALUE` changes one value, and the difference between two operators renders
  as Rust and TOML.
- **Profile → Explain → Prove.** `run` profiles one or more operators on one workload and
  explains each finding with its evidence and exactly one OpenDAL remedy (an `op.toml` path) and
  no number. `prove` is the only source of numbers: it sizes the remedy, runs A and B
  interleaved with a sequential test against a learned noise floor, and decides
  `improved | worse | inconclusive` on your objective (goodput by default, or p99). The result is
  a proven layer diff.
- **Findings use OpenDAL's layers:** `ConcurrentLimitLayer`, `RetryLayer` with jitter,
  `ThrottleLayer`, `TailCutLayer`, `TimeoutLayer`, `FoyerLayer`, read/write chunking and the
  `HttpFetch` settings. The catalog is `throttling`, `rate_limit`, `key_limit`, `bandwidth_cap`,
  `tail_stragglers`, `hung_requests`, `small_ranges`, `slow_multipart`, `repeated_reads`,
  `cold_connections`, `client_bound`, `errors` and `invalid_run`.
- **Four workload presets** (`small-files`, `large-objects`, `range-reads`, `list-stat`) replace
  the five of 5.0.

### Changed

- **CLI: four commands** (29 in 5.0): `oprobe run OPERATOR…`, `oprobe prove RUN [FINDING]`,
  `oprobe show [RUN|FILE]` (with `--list`, `--rm`, `--detail`, `--by`) and `oprobe lab
  [SCENARIO]`; `oprobe demo` is `oprobe run lab://demo`, and a bare `oprobe` opens the app.
  Global flags: `-o text|json`, `-q`, `--color`, `--non-interactive`.
- **Exit code 3** means that `prove` refuted the change (worse on the objective); 0, 1, 2, 4, 5
  and 130 are unchanged.
- **The app** is rebuilt on nsh with four views (Runs, Profile, Operator, Compare); in the
  Operator view a toggled layer is proven live. It speaks 简体中文 and English; the CLI and JSON
  output are English only.
- **Files and schemas:** `oprobe.run/6` and `oprobe.report/6`; `oprobe-trace` writes
  `oprobe.trace/6`. Six schemas are published (`report`, `prove`, `run-list`, `operator`,
  `error`, `events`).
- **Prove trials** are saved as children of their prove run and hidden from `show --list`.
- **Trust fixes:** censored open-loop arrivals count in every percentile; tail attribution
  follows the stage split (retry backoff is not "TTFB"); a saturated client feeds the verdict;
  "high" confidence requires the fit to explain most of the effect; intervals stay in range;
  throttle-driven failures are reported as throttling, not as an invalid run; counts agree with
  totals.
- **`oprobe-trace` is slim and stable.** The API is `layer(Config) -> (TraceLayer, Handle)`,
  `Handle::snapshot()`, `Handle::save(path)` / `Snapshot::save(path)` (a `.oprobe` profile that
  `oprobe show FILE` opens) and the `Exporter` hook; `Config` is a builder and public types are
  `#[non_exhaustive]`. The CLI's error codes and exit codes moved to `oprobe-core`; trace rows
  carry `FailureCode`. `schemars` is optional; the probe code, the microscope dialer, hyper and
  the root-store builder are gone. A real overhead benchmark
  (`cargo bench -p oprobe-trace --bench overhead`) replaces the self-reported number; the budget
  is 2 µs per operation.
- **Crates:** `oprobe-trace` is the published API. `oprobe-core` is still published, only so
  that `cargo install oprobe` works; it is documented as internal with no semver promise, and
  the crates pin each other with exact versions.
- **Releases:** every platform gets the app build and a CLI-only build
  (`oprobe-cli-<ver>-<target>` archives; `--no-default-features --features cli`). `install.sh
  --cli` / `install.ps1 -Cli` install it; `install.sh --help` prints help instead of installing.
- **`prove` needs at least 3 A/B pairs to decide:** with fewer (a small `--budget`), the verdict
  is `inconclusive` with a note; `--pairs` is at least 3. The objective's interval uses Student's
  t for the number of pairs, and a noise floor from a single A/A difference is doubled.
- **A budget breach mid-prove keeps the partial result:** the prove stops, prints and saves what
  it measured (`budget_exceeded: true`) and exits 4; its trials stay removable with `show --rm`.
- **`layers.tail_cut` carries every parameter oprobe applies:** `percentile` (50..99),
  `safety_factor` (1.5), `min_samples` (32), `min_deadline` ("50ms"), `max_deadline` (the
  operation timeout) and `window` ("60s"). The measured layer and the generated Rust are built
  from one parameter list, and the Rust spells out every value that differs from OpenDAL's
  defaults, so pasted code behaves as measured.
- **Docs** are rewritten around the loop: getting started, concepts, `op.toml`, the CLI,
  reading the profile, embedding, the app, install, troubleshooting, privacy and releasing.

### Removed

- **Commands:** `tune` (and its Bayesian optimiser), `verify` and `fix` as commands (they are
  `prove` now), `compare`, `baseline`, `watch`, `matrix`, `compat`, `doctor`, `probe`, `target`,
  `analyze`, `explain`, `runs` (now `show`), `top`/`gui` (now a bare `oprobe`), `config`,
  `cleanup`, `schema`, `capabilities`, `self-update`, `completions` and `man`.
- **The MCP server** (`oprobe mcp`, 21 tools, prompts and resources). Agents use `-o json` and
  the skill in `skills/oprobe/SKILL.md`.
- **The GitHub Action** (`action.yml`), baselines, noise-floor caching for CI, JUnit and PR
  comments.
- **Distributed workers**, the SDK clients (`aws-sdk`, `exec:`) and the language adapters.
- **The cost model** and price tables.
- **Output formats:** HTML, Markdown, NDJSON (the event stream on stdout), CSV, HAR and OTLP
  export; `-o` is `text` or `json`.
- **The microscope transport** (oprobe's own HTTP pool) and the in-house cache layer
  (`FoyerLayer` replaces it).
- **Internationalisation of the CLI** (`--lang`); the app keeps its own catalog.
- **Profiles** (`profiles/*.toml`), shell completions and man pages in the packages; the MSI's
  `.oprobe` file association and `oprobe://` links.
- **The minisign claim:** the README no longer promises a signature check; the installers verify
  a minisign signature only for releases that embed a public key.
- Docs: `ci.md`, `cost.md`, `agents.md`, `metrics.md`, `tuning.md`, `workloads.md`,
  `reading-the-report.md` (what is still true moved into the new pages).

### Known limitations

- **Validated without cloud credentials.** Every finding and every `prove` verdict has been
  checked against the lab, a fault-injecting proxy, MinIO, fake-gcs-server and Azurite — not
  yet against AWS S3, R2, GCS or Azure. Results name the environment they were measured in.
- **Throttling on OpenDAL's default retry** (1 s backoff, no jitter): a concurrency cap removes
  the throttling but often leaves goodput unchanged, so `prove` reports *inconclusive* on
  goodput; use `--objective p99` to judge such changes on latency.
- **`bandwidth_cap` on reads:** OpenDAL 0.59's `ThrottleLayer` shapes writes only, so `prove`
  sizes the cap from the fitted limit but cannot show a read-side gain.
- **`key_limit`'s remedy** is a change to the key layout, not a layer; `prove` tests a client-side
  cap as a stand-in and says so.
- **Production profiles** (`oprobe.trace/6`) hold requests, not operations: each request counts
  as one operation, findings that need operations or load variation are not derived, and
  `prove` refuses them.
- **`client_bound`** fires when the scheduler lags more than 5 ms at p99; on a busy shared
  machine it can lead the brief. Latency findings whose delay dwarfs that lag are kept.

## v5.0.0 — 2026-11-22

Design [v5](docs/design/v5.md). The changes under **Changed** are breaking.

### Changed

- **Workspace split.** The repository is a cargo workspace of three crates:
  `oprobe-trace` (the embeddable instrumentation: `TraceLayer`, the fidelity and microscope
  transports, `ReqRow`/`OpRow`, the recorder and aggregates), `oprobe-core` (engine, analysis,
  model, store, tune, lab, report renderers and the service layer) and `oprobe` (the binary:
  CLI, MCP server, TUI/GUI). The `oprobe` library no longer exports the engine under its own
  modules for embedding; depend on `oprobe-trace` or `oprobe-core`.
- **Service layer.** `oprobe_core::app::App` is the only entry point of the front ends, with
  typed requests and results (plan, run, tune, verify, fix, compare, explain, analyze, doctor,
  sample, discover, targets, runs, baselines, cleanup). `RunRequest` is a `RunSpec` plus
  `Overrides`, safety (budgets, read-only, allow-write), a `ClientChoice` and an optional
  `WorkerSet`.
- **MCP runs in-process.** `doctor`, `probe_endpoint`, `cleanup`, `verify_finding` and
  `recommend_config` call `App` instead of spawning `oprobe` child processes; a read-only server
  passes `allow_write: false` instead of `OPROBE_MCP_READ_ONLY`.
- **Report `oprobe.report/5`.** New sections: `client` (what generated the load; the 4.x
  `client` CPU/RSS block moved to `self.process`), `self`, `schedule`, `workers`, `dimensions`,
  `sampling`, and `capacity.hypotheses` (today's in-flight ceiling is one `inflight_limit`
  hypothesis). `compare` and `verify` gain an optional two-sided `net` verdict.
- **Run file `oprobe.run/5`.** A zstd stream of framed blocks: `header` (spec and client),
  columnar `segment`s of op and request rows, per-second `interval`s and the `report` last,
  streamed to disk (never encoded whole in memory). 4.x run files are not read.
- **Whole-operation sampling.** Beyond the row budget an operation is kept with all its
  requests or not at all: a time-stratified reservoir plus every failed or throttled operation
  and the slowest 1 % (`report.sampling`).
- **Always-on recorder.** `oprobe_trace::layer(Config) -> (TraceLayer, Handle)` instruments any
  OpenDAL operator; requests outside an operation scope are recorded in every shard. The `otel`
  feature emits `http.client.request.duration` with `oprobe.stage` and `oprobe.api`.
- The compare gate moved from `report/diff.rs` to `analysis/gate.rs`; `report/view.rs` is the
  shared presentation model of the terminal, Markdown and HTML renderers. The lab is a module
  directory (`lab/`), the finding catalog lives in `analysis/catalog.rs`.
- **Smaller binary.** Release builds use one codegen unit, fat LTO and stripping. Rarely used
  OpenDAL services (azdls, azfile, swift, tos, webhdfs, upyun, http) are behind cargo features
  (`all-services`); the default build covers s3, gcs, azblob, oss, cos, obs, b2, webdav, fs and
  memory.

### CLI, automation and distribution

- **Brief output wraps** to the terminal width (100 columns off a terminal, `COLUMNS` when set)
  and never truncates; `next` commands are printed whole. Throttled requests show their share,
  and an SLA without a throttle objective says so instead of "SLA met" alone.
- **Help tiers.** `--help` lists the common flags of large commands and names the headings of
  the rest; `--help-all` lists every flag.
- **Flags with units.** One throttle flag, `--max-throttle-ratio` (the SLA of `run`, the budget of
  `tune` and `fix`; `tune --max-throttle-ratio` and `--max-throttle-rate` are merged into it);
  `--max-error-ratio`; compare `--max-p99-increase-pct`, `--max-p50-increase-pct`,
  `--max-throughput-drop-pct`, `--max-error-increase-pp`, `--max-request-amp-increase-pct`,
  `--max-read-amp-increase-pct`, `--max-cost-increase-pct`; `compat --min-score-pct`. The 4.x
  names remain as hidden aliases.
- **Dynamic completions.** `oprobe completions SHELL` completes target names, run ids, labels and
  finding codes live; `--static` prints the 4.x script.
- **简体中文.** `--lang zh-CN` (or `OPROBE_LANG`, `LC_ALL`, `LC_MESSAGES`, `LANG`) localizes the
  brief, the findings' cause and advice, and error labels and codes; the catalog
  (`oprobe_core::i18n`) is shared with the app. JSON output stays English.
- **watch exports.** OTLP metrics are one cumulative stream per session with a stable
  `service.instance.id` and the target (no run id per window), honour
  `OTEL_EXPORTER_OTLP_HEADERS` and are protobuf by default (`OTEL_EXPORTER_OTLP_PROTOCOL=http/json`
  for JSON). Prometheus series carry a `target` label, with `oprobe_build_info`,
  `oprobe_last_success_timestamp_seconds`, HELP text and `/healthz`.
- **GitHub Action.** `compare --strict` by default (`strict`), the data directory (noise floor,
  capacity history) cached per target across jobs (`cache-data`), and `repeat`, `calibrate`,
  `calibrate-repeat` inputs.
- **Verified updates.** `install.sh`, `install.ps1` and `oprobe self-update` check the GitHub
  build provenance (`gh attestation verify`) when the GitHub CLI is logged in, else a minisign
  signature over `SHA256SUMS` (`SHA256SUMS.minisig`, signed by the release when `MINISIGN_KEY`
  is set); `OPROBE_VERIFY` / `--verify auto|require|checksum`. The self-update result gains
  `verified_by`.
- **Supply chain and CI.** Every action is pinned by commit SHA with Dependabot updates, release
  jobs use no caches, `cargo deny` checks advisories, licenses, bans and sources (`deny.toml`;
  RUSTSEC-2023-0071 documented), pull requests test on Linux, macOS and Windows in debug with
  cargo-nextest with cancel-in-progress, and release builds and installers run on main and
  nightly only. crates.io publishes `oprobe-trace`, `oprobe-core`, `oprobe` in order.
- Text: "1 request" (not "1 requests"); watch prints SLO values in their unit.

### Added (stream SCALE: clients and distributed load, design v5 §7–§8)

- **`--client aws-sdk | exec:COMMAND`.** Drive any workload with aws-sdk-s3 (cargo feature
  `aws-sdk`, over oprobe's instrumented transport) or with an external adapter speaking the
  versioned oprobe client protocol `oprobe.client/1` (NDJSON over stdin/stdout, documented in
  [docs/clients.md](https://github.com/hxddh/oprobe/blob/v5.0.0/docs/clients.md); schemas `client-hello`, `client-hello-reply`,
  `client-op`, `client-result`). `report.client` names the client, its version and the stages
  it observes; findings that need other stages are suppressed with a warning. The client is
  never stored in a run's spec. Reference adapters in `adapters/`: `minimal` (Python standard
  library), `boto3`, `awscrt` and `go-sdk` (aws-sdk-go-v2 with `httptrace`).
- **`oprobe worker` and `--workers host:port[*WEIGHT],… | local:N`.** Token-authenticated
  workers (`oprobe.worker/1`, h2c or TLS); the coordinator checks versions and clock offsets,
  splits concurrency, rate, dataset and budgets, starts every worker at one instant, enforces
  the global budgets, fans out cancellation and merges the workers' snapshots and trace rows
  into one run with `report.workers[]` and `report.dimensions.workers[]`.

### Added (stream MEAS: measurement, design v5 §3)

- **Open-loop schedule stage.** Open-loop runs time every operation from its intended start: the
  `schedule` stage (intended → actual start) is part of its latency, and arrivals that never
  started before the window ended are counted as censored latencies in the tail ("≥" values)
  instead of being dropped. `report.schedule` gives `open_loop`, `arrivals`,
  `intended_ops_count`, `missed_arrivals_count`/`_ratio`, `schedule_stage` and
  `max_schedule_lag_ms`; a closed-loop run says `open_loop: false`.
- **Arrival shapes.** `--arrivals constant|poisson` and a time-varying rate with
  `--shape ramp:FROM..TO/D | step:R1,R2,…/D | diurnal[:MIN..MAX/PERIOD]`. Over `--workers` the
  shape is scaled by each worker's weight and every worker draws its own Poisson seed.
  A constant pace never bursts its backlog after a stall: late arrivals leave at most 4 at
  once, then at the nominal spacing, keeping their intended start (the lag shows in latency).
- **Log replay.** `--replay FILE` replays an S3 server access log, CloudTrail S3 data events or
  an oprobe run file, with `--speed N` and `--map-prefix FROM=TO` (repeatable); writes outside
  the run prefix are refused. Replays are split by key over local workers and refused for
  remote ones.
- **Self probe.** `report.self` measures the load generator: scheduling lag, Tokio runtime busy
  share, CPU after warmup, RSS, the observer's cost per operation and `client_saturated`.
- **Streamed run file.** Rows go to a writer thread that appends columnar segments while the
  run measures; past `trace.max_requests` every failed or throttled operation is kept and the
  rest thinned. A run keeps only a 100k-row sample in memory, so memory stays flat on long runs.
  The interval series adds p90, p99.9, max, in-flight, new connections, CPU, missed arrivals and
  heatmap columns, at 1 s for the first ten minutes and 10 s after.
- **Server signals.** Requests record the provider's error code (from the body, first 4 KiB),
  S3 `x-amz-id-2`, the bucket region, `Server-Timing` and the CDN cache status.
- **HTTP/2 stream waits.** The time a request waits for a stream slot (`stream_wait`, part of
  `queue`), flow-control stalls and the streams open on the connection; the microscope transport
  opens several HTTP/2 connections per host by stream budget.
- **Lab protocols and HTTP/2 preflight.** `lab://NAME?proto=h1|h2c|https|h2`; lab servers speak
  h2c by default, so `--http h2` works on `lab://` targets, and TLS variants trust the lab CA.
  With `--http h2` a target without HTTP/2 is refused up front (`net.http`, with a hint) instead
  of failing every request.
- **Kernel upload acknowledgement, min RTT, retransmits.** TCP samples keep the minimum RTT,
  unsent and unacknowledged bytes, lost segments, bytes acknowledged and pacing; every request
  samples its connection and carries the retransmits since the previous sample. On Linux,
  HTTP/1 uploads through the microscope transport poll `TCP_INFO` until the last byte is
  acknowledged: `upload` ends at the acknowledgement and `server` (TTFB) starts from it.
- **`report.dimensions`.** Where the traffic and the trouble are, from aggregates: prefixes,
  hot keys (at most 20, with their share of the throttling), size buckets and cold vs warm reads,
  each with its share, throttled and error ratios and p99.
- **Object size distributions.** `--object-size dist:lognormal(MEDIAN,SIGMA)` or
  `--object-size file:PATH` (one size per line) next to a fixed size.
- **Cold-start sample.** Warmup used to absorb every dial; `connections.cold_start` now reports
  the connections dialed at the start of warmup, their connect time and the latency of the
  operations that waited for them.
- **`schedule_backlog` finding.** More than 1 % of the open-loop arrivals never started: the
  tail holds censored values and throughput is what the client managed; capacity advice is
  suppressed.
- Distributed runs merge all of the above across workers (self, dimensions, the open-loop
  fields, timelines and cold starts).

### Added (stream ANA: analysis, design v5 §4)

- **Competing limit models.** Capacity fits in-flight, token-bucket rate, per-key,
  time-varying, queueing, bandwidth-cap and client-bound hypotheses and selects one by BIC
  (`capacity.hypotheses`); the 4.x ceiling and rate fields follow the selected hypothesis. The
  lab gains limit faults with one scenario each: `ratelimit`, `hotkey`, `bandwidth`, `queueing`
  (an M/M/4 queue), `timevarying` and `noisy` (random 5xx unrelated to the load).
  The in-flight ceiling's `lo..hi` bracket spans every plausible split plus one level of
  measurement error; `requests` is the likeliest split and the safe concurrency, tune and the
  in-flight advice apply their headroom to it (4.x used `lo`).
- **Advice per limit model.** The throttling finding's advice depends on the selected
  hypothesis (rate, per-key, time-varying, random, inconclusive); a queue, a bandwidth cap or a
  busy client no longer gets "add workers". Retried 5xx are reported even under throttling, and
  `cache_opportunity` needs real data or a stated skew.
- **Two-sided verify with an SPRT.** `verify` runs 2 to 8 interleaved pairs (`--repeat`) and
  stops a finding early once its sequential test decides, with bounded log-ratio and
  Wilson/Newcombe intervals; each finding gets a net verdict (`improved`, `regressed`,
  `traded`, `no_change`, `inconclusive`), the same one `compare` shows for those runs. A loss
  within a confirmed prediction (fewer streams under a bandwidth cap) never refutes a finding.
- **Three-tier gate.** Each compare check is `fail` (significantly worse and over the limit),
  `warn` (significantly worse within the limit) or `inconclusive` (not significant, but the
  interval reaches past the limit), next to `pass`/`improved`; the gate verdict gains `warned`
  and `inconclusive`. Intervals are log-ratio and pooled block bootstraps instead of
  t-intervals on two runs (run-level once either side has 3+ runs), `compare` reports a net
  verdict, and `compare --fail-on-warn` makes a warn fail the gate (exit 3).
- **Fix menu.** `fix` offers 2 to 4 Pareto options, each with goodput, p99, throttling, monthly
  cost and whether it was verified.
- **Tune 5.** A rate-limit hypothesis adds paced rate trials; Gaussian-process surrogates of
  goodput and the throttle ratio pick the next concurrency by constrained expected improvement;
  a measured configuration beyond the fixed headroom is accepted when the posterior risk of
  exceeding the throttle budget is at most `--risk` (default 0.05), and is then reported as
  `safe_concurrency`. Under a queue or a bandwidth cap the tuner prefers the lowest-latency
  configuration on the plateau. Trial goodput counts only the in-window operations that
  finished by the deadline, so a large closed loop no longer looks faster than it is.
- **Bill-grade cost.** Price tables gain storage classes (minimum billable size and duration,
  retrieval fees), egress tiers with free allowances, inter-region transfer and per-provider
  error billing; the cost spec takes `storage_class` (`standard`, `infrequent`, `archive`) and
  `inter_region_fraction`. The AWS egress note is corrected.
- **Deterministic lab queue.** The lab's queue runs on virtual time, so its capacity is exactly
  servers ÷ service time whatever the timer resolution; on Windows the lab asks for 1 ms timers.
  In-flight ceilings tolerate a client that counts in-flight requests one level off.

### Security and MCP (stream SEC, design v5 §5–§6)

- **Private store files.** On unix, store files are created `0600` and new directories `0700`.
- **Lab exposure.** `oprobe lab` refuses a non-loopback `--bind` unless `--allow-remote`, caps
  object bodies, the in-memory store and open connections (`--max-object-size`,
  `--max-store-size`, `--max-connections`) and times out slow request headers.
- **MCP default budgets.** Every run the MCP server starts is limited to 50 000 requests,
  2 minutes, $1 and 5 GiB unless the server's own flags say otherwise; a tool call can only
  lower them.
- **Credential-safe overrides.** A tool call may not point a configured or credentialed target
  elsewhere (endpoint, proxy, insecure, options, `set`): overrides are accepted only for
  unsigned requests and `memory://` / `lab://`, never towards link-local addresses.
  `probe_endpoint` refuses loopback, private, link-local and reserved addresses unless
  `--allow-private-endpoints`.
- **HTTP bearer token.** `oprobe mcp --http` requires a bearer token (a new one written to
  `<data>/mcp-token`, mode 0600, at every start, or `--token-file`), compared in constant time.
  A non-loopback bind needs `--http-allow-remote` and TLS (`--tls-cert`/`--tls-key`) or
  `--insecure-remote`; connections (`--max-connections`), bodies and header time are limited.
- **Untrusted text.** Object keys and service messages are escaped, bounded and kept in
  untrusted fields, out of the tools' text content.
- **No client or workers via MCP.** Tool arguments and `set` keys that name a load client or
  workers are refused (`safety.refused`), and so are replays of runs that used them.
- **Jobs.** `verify_finding` and `recommend_config` are jobs; `doctor`, probes, `sample` and
  `cleanup` continue as jobs after 5 s; `start_run` waits at most 5 s; `get_run` and
  `cancel_run` handle every job.
- **Compact responses.** `tools/list` shrinks from 442 KB to 51 KB (compact input schemas,
  output schemas that name their `oprobe://schema` resource); results are summaries by default
  (`detail=summary|full`; `include_report` is accepted as an alias of `full`), `list_runs`
  pages with a cursor and `oprobe://runs/{id}/slowest` pages five operations at a time.
- **New tools.** `ask_run` (questions about a stored run, answered from its report with cited
  fields, no model), `save_target` and `apply_profile` (both need `--allow-write`).
- **Next steps as MCP calls.** Every next step carries an MCP call, derived from its CLI command
  when it has none (`target add` → `save_target`, `fix` → `recommend_config`, `run --from` →
  `start_run`, …); capabilities report the default budgets and the bearer auth.

### App (terminal and native workbench, design v5 §9)

- **Target Health main screen.** The app opens on live tiles with sparklines of the last runs
  and the baseline band, the selected limit hypothesis, a primary Fix action with its
  prediction (opening the fix menu) and an annotated run history.
- **Per-operation waterfall.** Drill into one operation's requests (stages, retry backoff,
  critical path, compared with a typical operation) from the timeline, the heatmap brush or the
  waterfall command. The timeline opens on the p99 operations, slowest first.
- **One verdict source.** Compare and Verify show one net verdict through `App::compare`, with
  one vocabulary and colour scale for verdicts, severities and gate checks; a warn check reads
  "worse (within limit)", and a large change without significance is inconclusive, never
  "same". Test Connection runs a read-only doctor through `App`.
- **Honest terminal charts.** Gutters as wide as their labels, no grid in a terminal, x labels
  never overlapping, text swatches in legends.
- **Toasts** take the terminal's status row instead of drawing over content; terminal
  notifications use OSC 9 or the bell.
- **Provisional live findings** with a confidence while a run measures, an early-numbers flag
  and the tuner's ETA. Findings use the shared presentation with readable evidence labels, and
  CLI commands in advice become buttons.
- **`oprobe://` view links.** `oprobe://run/ID?view=…` (and `oprobe gui LINK`) opens the run and
  restores its view; the scheme and `.oprobe` files are registered by the Linux desktop entry,
  the macOS `Info.plist` and the Windows installer.
- **Markdown exports carry links** to the shown view.
- Also: keyboard heatmap brush and sort keys, a fuzzy command palette with shortcuts and the
  reason a command is disabled, per-platform shortcut labels and icons, app text size, and the
  language taken from the OS. `RunSummary` gains `preset` and `throttled_request_ratio`.
- **Live snapshots on the event bus.** `EventBus` gains an in-process live stream (engine
  snapshots, cleanup, the finished run, budget stops); it is never serialized, so CLI and MCP
  output are unchanged. The app's run job goes through `App::run`.

### Known limitations

- There are no `oprobe probe limits` or `oprobe probe semantics` commands.
- TCP info (RTT, retransmits, upload acknowledgement) is not collected on Windows; the upload
  acknowledgement is Linux only.
- `--workers` refuses `--repeat` and `--baseline`.
- `compare` does not flag runs made with different load clients (`report.client`).
- The app's tuner job still calls `engine::measure` directly instead of going through `App`.
- Plain `oprobe run` reports still count operations that started in the window and finish
  while draining after the deadline (the tuner's trials do not).
- The release binary (about 60 MB with the default features) misses the 45 MB target of design
  v5.
- Installers are still not signed with a developer certificate (see 4.0's notes).

## v4.0.2 — 2026-11-21

### Fixed

- MCP `recommend_config` with `from` and no `target` forwards the call's target overrides
  (`region`, `anonymous`, `endpoint`, `options`, …) to the `fix` it runs, as they were applied to
  the profile the server checked; they were dropped, so the measurement used the stored settings.

## v4.0.1 — 2026-11-21

A patch release for four review findings in 4.0.0; no breaking changes.

### Security

- **MCP `recommend_config` could write on a read-only server.** With `from` naming a run that used
  `--existing`, the call passed the read-only check, but the child `oprobe fix` was rebuilt from the call's own
  arguments: the `--existing` prefix (and any `set`) was lost and the child uploaded a generated dataset to the
  target, bypassing `--allow-write`. The child is now `fix --from RUN --set …` with every workload flag, so it
  measures exactly the checked workload, plus `--read-only` whenever the server would refuse the write;
  `verify_finding` passes `--read-only` the same way. As defense in depth, a read-only server sets
  `OPROBE_MCP_READ_ONLY=1` on its child commands, which then refuse any measurement that would write to a
  target outside their own process.
- **Secrets in target URLs were stored in reports and run files.** `spec.target_ref` kept the target as typed
  (`webdav://alice:hunter2@host/files`, `s3://bucket?secret_access_key=…`) and `spec.profile.target.url` kept
  secret query parameters; both reached run files, `--json` reports, replay commands, next steps and the
  dry-run plan. Passwords and query parameters with secret names (`secret`, `key`, `token`, `password`,
  `credential`, `sas`, `sig`, `signature`, `session`, …) are now removed; replay resolves credentials again from
  the environment, profile or configured target. Run files written by 4.0.0 keep what they stored.
- **`verify`, `fix` and `baseline calibrate` budgets now cover the whole command.** Each replay of `verify
  --repeat N` used a fresh guard, so the command could spend N × (findings + 1) times `--max-requests`,
  `--max-bytes`, `--max-cost-usd` and `--max-duration` (MCP `verify_finding` forwards the server's budgets into
  the same path). One guard is now shared by every replay, by the diagnosis, tuning and verification of
  `fix`, and by the runs of `baseline calibrate`, as with `run --repeat`; the first breach stops the command
  (exit 4, the partial run kept).

### Fixed

- `oprobe fix --no-save` failed at verification (it replayed the diagnosis run by id, and that run was never
  stored); the replays now start from the diagnosis in memory.
- `oprobe baseline calibrate --from RUN --dry-run` replayed the run instead of printing the plan.

### Added

- `oprobe fix --from RUNREF [--set KEY=VALUE]…`: fix the workload of a stored run (resolved like `run --from`).

## v4.0.0 — 2026-11-21

oprobe 4: *one model, one spec, one loop* ([docs/design/v4.md](docs/design/v4.md)). Nothing reads 3.x run files
or reports.

### Foundation (breaking)

- **Run spec**: every report carries `spec` (`oprobe.report/4`; run files are `oprobe.run/4`) — the resolved
  profile with secrets redacted, the target as given, the seed, `--existing` and the label. `oprobe run --from
  RUNREF [--set key=value]… [flags]` replays a stored run (credentials are resolved again from the target);
  `--set` changes any knob, workload, SLA or cost setting (`oprobe run … --set seed=7` works without
  `--from` too). `config::defaults()` is the single source of built-in defaults.
- **Findings' verifications** are `{ description, overrides, command, rerun, replay, expect }`: `command` is
  `oprobe verify RUN CODE`, `rerun` is `oprobe run --from RUN --set …`, `replay` is a self-contained
  `oprobe run TARGET …` that keeps every setting of the run (warmup, seed, mix, dataset, endpoint, region, HTTP
  version, tail-cut, rate, `--existing`, `--max-ops`) and changes only the advice. The 3.x `command: Option`
  is gone.
- **Capacity model**: `report.capacity` estimates the in-flight ceiling from the request rows (the levels at
  which throttling starts, bracketed `lo`/`hi`), the per-operation request shape (a parquet scan peaks at 4
  requests in flight, not its 6.3 requests per op), `safe_concurrency(headroom)` and `predict(concurrency)`.
  Ceilings are remembered per target and workload in `<data>/capacity.toml`.
- **Target identity**: `--allow-target` on the MCP server compares normalised identities (scheme and bucket
  case, default ports, `.`/`..`/`//`, trailing `/`, query) on whole path segments; `..` above a root and
  `existing` prefixes that leave the allowed target are refused (fixes the `fs://…/allowed/../other` bypass).
- **Typed input**: one parser per input kind (`src/input.rs`) behind clap, the profile and config loaders and
  MCP, with "did you mean" hints. Bad input is never `internal` any more, and the CLI and MCP give the same
  code; the message-matching classifier is gone. Provider aliases (`aws`, `gcp`, `google`, `azure`, `r2`, `b2`,
  `oss`, `aliyun`) are accepted. Missing credentials are `auth.no_credentials`. New code
  `usage.unknown_baseline`. `--object-size 0`, `--endpoint ftp://…`, a missing `--config` file, negative
  durations and amounts and `target add` of an existing name (now needs `--replace`) are refused; `top -o json`
  and `gui` without the feature exit 2 with a JSON error.
- **Envelope**: every JSON command result carries `next` (`{ title, cli, mcp: { tool, arguments } }`) and
  `warnings` (including the command's stderr warnings). Doctor's `next_command`, explain's `next_commands`,
  the demo's `next_commands` and MCP `get_run`'s prose `next` moved onto it. Schemas are under
  `…/schemas/4/`; new schemas: `run-spec`, `overrides`, `capacity`, `capacity-history`, `verification`,
  `recommendation`, `next-step`, `target-id`, `defaults`.
- **Lab**: new `lab://parquet` scenario (503 above 24 in flight, no stragglers) for the parquet preset.

### Analysis: one capacity model behind every recommendation

- Every finding that mentions concurrency (`throttling`, `server_latency`, `small_objects`, `client_queue`)
  and `simulate::concurrency` ask the capacity model. Following a suggestion never pushes past the measured
  ceiling, and runs under the ceiling reuse the remembered one. The 3.x ping-pong is gone: on a parquet lab
  the findings used to say 16 → 3 → 6 → 12, and on small files "try 44" after a clean run at 22. Each
  verification's `expect` holds the predicted goodput with its interval and the throttle budget.
- **Throttling is defined once**: `summary.throttled_request_ratio` (throttled responses / requests, used by
  the SLA) and `summary.throttled_op_ratio`. `throttle_ratio` is gone, and `sla.max_throttle_ratio` is now
  `max_throttled_request_ratio`.
- **Throughput counts successful operations** (`summary.ops_per_s`; `attempted_ops_per_s` counts all).
- **Invalid runs** (no ops, errors above the SLA, a window shorter than the warmup) and **interrupted runs**
  keep only correctness findings plus `run_invalid` / `run_partial`. `report.run.partial` records why, the
  warning is in `report.warnings`, and partial or invalid runs are refused as baselines.
- **Tail-cut**:
  - The simulator uses the layer's own rule (p95 × 1.5, at least 50 ms, 32 samples). A run with tail-cut on
    is never told to try it.
  - OpenDAL 0.59's tail-cut layer is blind for its first 10 s. Runs show how long it was blind, and the
    suggestion lengthens short runs.
- **Error advice per class**: credential advice only for authentication failures. Retry-exhausted 429/503
  failures fold into throttling.
- **Tail attribution** ignores the kernel RTT when it tracks server delay (loopback, correlated with TTFB).
  The straggler API is chosen stably.
- **Units**: integer `_count` fields everywhere; fractions renamed `_mean`. One percentile estimator.
- **Readable evidence**: the HTML, Markdown and text evidence uses human labels, units and percentages.
  Every bill that includes storage says "(assumed 1 TiB stored — set --stored-gib)".

### Tune, verify, fix, compare

- **`oprobe verify RUN [CODE|--all] [--repeat N]`** replays the run interleaved (A B A B…) with each
  finding's change. It compares the sides and answers `confirmed`, `refuted` or `inconclusive` per
  expectation, with numbers. Outcomes calibrate the capacity history (`capacity::calibrate`).
- **`oprobe fix TARGET`** runs diagnose → tune → verify. It returns a `Recommendation` (knobs, profile
  TOML, Rust snippet, deltas, `confirmed`) and a profile patch (`--write-profile`).
- **Tune**:
  - **Objective and budget**: optimises **goodput** by default (`p99`, `cost` and `balanced` also exist)
    within a throttle budget (`--max-throttle-ratio`, default 0.1 % of requests). Throttling within the
    budget no longer stops the ceiling search.
  - **Search**: bisection repeats trials at the boundary (`--boundary-repeats`). The margin
    (`--headroom-ratio`, default 15 %) is counted in requests in flight and re-checked after io and range
    steps.
  - **Reporting**: an infeasible baseline is reported as such, and deltas are taken against the best
    feasible trial. There is no more "−61 % vs baseline" headline. The cost of the margin and the Pareto
    front are shown.
  - **Recommendation**: in the tune JSON and in MCP `start_tune`. The emitted profile has no environment
    defaults such as `proxy`.
- **Compare**:
  - **Identity**: a verdict needs the same target identity and workload; otherwise `comparable: false`
    with the reasons (exit 2 under `--strict`).
  - **Statistics**: one run per side uses a block bootstrap over time windows, labelled low confidence.
    Several runs use a Welch interval over per-run values.
  - **Noise floor**: `<data>/noise.toml`, filled by `oprobe baseline calibrate` and verify's A/A pairs.
  - **Count floors**: 0 → 1 throttled response no longer fails the gate.
  - **Gate checks**: `{ id, unit, baseline, candidate, delta_ratio, limit_ratio, verdict }`.
  - **Text output**: compare sizes its columns to their content and summarises long values.

### CLI and agents

- **Next steps everywhere**: every command result has `next` steps with both a CLI command and an MCP call.
  MCP `start_run` and `plan_run` take `from` and `set`.
- **New MCP tools**: `discover_targets`, `sample_objects` (read-only), `verify_finding`, `recommend_config`.
  New CLI commands: `oprobe target discover` (credential sources by name only) and `oprobe target sample`.
  `oprobe` with no command and no terminal prints the discovery.
- **Formats per command**: `-o` outside a command's formats is refused before it runs, and `capabilities`
  lists them. `completions` and `man` are text only.
- **Schema rules**: the unit and enum rules are checked on every schema.
- **MCP server**: `lab://` targets are allowed on a read-only server. Unknown tool arguments are refused with
  a hint. `get_run` turns `done` atomically with its last event, and progress never overshoots.
- **Safer defaults**:
  - `doctor` is read-only (`--write-probe` opts in) and names what it sees, with an object sample.
  - `cleanup` is a dry run unless `--yes`.
  - Doctor failures show a summarised cause (raw output with `-v`).
- **Better errors**:
  - Backend-config errors name `--option KEY=VALUE` and `[targets.NAME.options]`.
  - New codes `net.rate_limited` and `net.http` for non-storage APIs.
  - A warmup at least as long as the duration warns.

### App (GUI and terminal)

- **Add Target**: discovery of credential sources, a read-only connection test, and save to the config.
- **Re-run and Verify** are built from the run's spec, so nothing is dropped. Verify opens Compare with a
  confirmed/refuted/inconclusive banner.
- **One set of defaults** with the CLI (tune, demo, cost).
- **Run list**:
  - The list is live: it watches the runs directory and refreshes on focus.
  - Partial runs get a badge; a budget stop is not a failure.
  - "Stopped during warmup" replaces 0 ops/s.
  - Search, "show more" and a truthful run count.
- **Compare**: defaults to the same target and workload. Selectors never wrap, and a non-comparable pair says
  why.
- **Commands**: one context-aware command list drives the menu bar and the ⌘K palette (Verify, Open Run,
  Switch Target, Add Target, Fix, Export…).
- **Keyboard**: letter shortcuts never fire in text fields, sheets focus their first field, Enter submits,
  Esc cancels, and the terminal shows a focus band.
- **Accessibility**: every button has an accessible label, and charts carry a text summary and a data table.
- **Overview**: a THROTTLED tile, and the cost tile labels assumed storage.
- **Layout**: works at 120×30 and in narrow windows (tiles wrap, Cost becomes one column, numbers never
  wrap).
- **Live views**:
  - live series append instead of rebuilding;
  - chart paths are cached;
  - the crosshair has its own layer;
  - live phases (preparing, warmup, measuring, cleanup) are shown;
  - the tune result offers Run, Verify, Save profile and Rust snippet.

### Onboarding and distribution

- **The demo is the lab**: `oprobe demo` runs exactly `oprobe run lab://demo`. Every lab scenario has a
  default workload, applied when no flag says otherwise: `lab://demo` is small-files (64 objects of 64 KiB),
  32 workers, 0.5 s warmup, 8 s; `lab://parquet` is the parquet preset with 8 workers. The demo used to
  measure `s3://demo/bench`, so `compare` flagged a different target, dataset and mix against
  `run lab://demo`; now both have the same target identity and `workload_hash`.
- **Demo next steps are replays**: `oprobe run --from RUN`, `oprobe compare RUN last`, `oprobe verify RUN
  CODE` and `oprobe run --from RUN s3://YOUR-BUCKET/…`, with MCP calls in the envelope's `next`.
- **Installers**: `install.sh` and `install.ps1` resolve the latest version from the release's `latest.json`,
  then the `releases/latest` redirect, then the API, so GitHub's anonymous API rate limit no longer breaks an
  install. `OPROBE_VERSION` still pins a version; `OPROBE_RELEASE_BASE` points them at a mirror. `install.sh`
  offers to add the install directory to the zsh, bash or fish rc file (asking on `/dev/tty` when piped;
  `OPROBE_MODIFY_PATH=1|0` decides without asking). `install.ps1` updates the user `PATH` and the current
  session's `$env:Path`, uses `-UseBasicParsing` and a silent progress bar, and detects ARM64 Windows from the
  OS (it used to install the x64 build under emulation).
- **`self-update`** reads `latest.json` before the API (`release_source: latest_json | api` in its output)
  and verifies against the SHA-256 listed there. A GitHub 403 or 429 is `net.unreachable` (retryable), never
  `storage.throttled`; an unknown `--to` tag is `usage.invalid_argument`.
- **Package managers are published**: on each stable release, the workflow updates the Homebrew tap
  `hxddh/homebrew-tap` (`brew install hxddh/tap/oprobe`, `brew install --cask hxddh/tap/oprobe-app`), the
  Scoop bucket `hxddh/scoop-bucket` and opens a winget-pkgs pull request, each when its secret (`TAP_TOKEN`,
  `SCOOP_TOKEN`, `WINGET_TOKEN`) exists and skipped with a warning otherwise. The formula and the cask have
  distinct names (`oprobe`, `oprobe-app`; the cask asset is now `oprobe-app.rb`). The Scoop manifest's
  `checkver` reads `latest.json` and its `autoupdate` takes hashes from `SHA256SUMS`. The docs say that
  `winget install hxddh.oprobe` works only once the package is accepted.
- **GitHub Action** (`uses: hxddh/oprobe@v4`): `version` defaults to `latest-major`, the newest release of
  the action's major version (`latest` and exact versions still work). The pull-request comment step has
  `continue-on-error` (fork PRs get a read-only token), a named baseline is saved to the cache only when it
  is replaced, and `args` / `compare-args` are split with shell quoting but never evaluated.
- **CI** runs both installers against a local fake release (`scripts/test-install.sh`,
  `scripts/test-install.ps1`), shellchecks the scripts strictly and checks the generated manifests.

## v3.0.0 — 2026-11-20

oprobe 3 turns a benchmark into a product: **see every request your object-storage client makes, know where
the time and money go and what to change — usable by people, CI and agents alike.** Every run is saved as one
`.oprobe` file; every command has typed output (`-o text|json|ndjson|md|html`), stable error codes and exit
codes. Nothing reads 2.x reports or flags.

### Highlights

- **`oprobe demo`**: zero flags. A local lab with throttling above a concurrency limit and 1-in-40 stragglers,
  measured and narrated step by step, ending with how to measure your own bucket.
- **Guided first run**: `oprobe run` with no target in a terminal offers the demo, the AWS profiles, Google
  application default credentials and Azure storage variables found on the machine, or a URL, and saves the
  choice as a named target.
- **Answers first**: the default output of `oprobe run` is at most 20 lines in 80 columns — verdict, top
  findings (cause · evidence · advice · next command), key numbers, and `oprobe runs show <id>` for the rest.
- **Findings with evidence**: every diagnosis item has a stable code, severity, one-sentence cause, evidence
  (numbers, operation ids, time windows), advice and, where possible, a command that verifies it;
  `oprobe explain` narrates a run or documents a finding code.
- **Single-file HTML report** (`-o html` on `run`, `runs show`, `compare`): SVG charts with real axes (log
  latency), a latency heatmap, stage shares, findings with evidence, waterfalls of the slowest operations,
  a filterable and sortable table of every request, network, cost and environment; light/dark, offline,
  printable.
- **Run history**: `oprobe runs list|show|open|export|rm|gc`; RUNREFs (`last`, `last~1`, an id prefix, a
  label or a file); `runs show --detail`; `runs open` opens the run in the app.
- **Named targets and configuration**: `oprobe target add|list|show|rm|test` (`add` runs a quick read-only
  check; `test` is the full doctor), `credentials = "env" | "profile:NAME" | "anonymous"`,
  `oprobe config show` (every value with its source), `config path`, `config edit`.
- **Regression gate on runs**: `oprobe compare A B` and named baselines (`oprobe baseline`, `run --baseline`),
  configuration differences listed first, Markdown and JUnit.
- **GitHub Action** (`uses: hxddh/oprobe@v3`): installs a pinned, checksum-verified release, runs, compares
  against a file or a named baseline kept in the Actions cache, uploads the run and the HTML report, keeps one
  sticky PR comment up to date, and fails on regression.
- **Agents**: `oprobe mcp` (MCP server; read-only unless `--allow-write`, budgets, progress notifications),
  `oprobe schema` (JSON Schemas of every output), `oprobe capabilities`, the `oprobe.events/1` NDJSON stream,
  `AGENTS.md`, `llms.txt` / `llms-full.txt`.
- **Deeper observability**: storage API attribution from OpenDAL's `ServiceOperation`, retry backoff as its own
  share, per-remote-address and per-connection splits, TCP_INFO and TLS handshake kind/resumption, outlier
  attribution (`oprobe analyze`), capability-aware workloads (batched delete, copy, paged list, presigned GET,
  footer reads, conditional writes), `oprobe compat` (correctness and compatibility score), `oprobe watch`
  (continuous probing, SLOs, Prometheus, OTLP), `oprobe matrix` (rank targets or knob values), exports to
  CSV, HAR, NDJSON and OTLP.
- **Safety rails**: `--dry-run` plans (requests, bytes, objects, USD, ETA), budgets (`--max-cost-usd`,
  `--max-requests`, `--max-bytes`, `--max-duration`, exit 4), `--read-only` (exit 5), writes confined to
  `<prefix>/oprobe-run-<id>/`, `--idempotency-key`, preflight before any write.
- **The app**: three panes (targets · runs · baselines / run inspector / selected request), virtualized request
  table, timeline waterfall with zoom and brush, compare, command palette; `oprobe gui --open FILE`.
- **`oprobe self-update`**: checks GitHub Releases, verifies the download against `SHA256SUMS`, checks that
  the new binary runs and replaces it atomically; refuses package-managed installs with their update command.

### Distribution

- New release assets: Homebrew cask for the `.dmg` (`oprobe.cask.rb`) next to the formula, winget manifests
  (`winget-manifests.zip`), `latest.json` (every asset's URL, size and SHA-256); `SHA256SUMS` covers every
  asset including the manifests.
- **SLSA build provenance** for every asset (`gh attestation verify FILE --repo hxddh/oprobe`).
- Packages remain unsigned (no certificates); [docs/install.md](docs/install.md#first-open-of-unsigned-packages)
  explains the first open on macOS 15+ (Privacy & Security → Open Anyway) and Windows SmartScreen.
- Release notes come from this file; CI checks the docs (links, the generated CLI reference in `docs/cli.md`).

### Documentation

Rewritten around the product: getting started, concepts (targets, runs, baselines, findings), the generated
CLI reference, workloads and presets, metrics (with `--microscope`-only values marked), reading the report,
CI, install, troubleshooting, privacy (no telemetry), releasing; README in English and Chinese.

### Shared core (breaking)

- **Run store**: every `oprobe run` / `tune` is saved as `runs/<id>.oprobe` (zstd NDJSON,
  `oprobe.run/3`: report + one row per operation and per request) with a `.json` sidecar under
  `$OPROBE_DATA_DIR`. `oprobe runs list|show|rm|gc`; runs are referenced by id, id prefix,
  `last`, `last~N`, label or path.
- **Report v3** (`oprobe.report/3`): `run`, `verdict {level, headline, exit_code}`,
  `knobs {requested, effective}`, `stages`, `network`, `heatmap`, `findings`, `slowest` (op ids);
  every numeric field carries its unit. 2.x reports are not read.
- **Global `-o/--output text|json|ndjson|md|html`**; stdout carries
  only the result; `-o ndjson` streams `oprobe.events/1`. `--format` is gone; `--option` lost
  its `-o` short flag.
- **Classified errors**: stable codes (`net.timeout`, `safety.read_only`, …) and exit codes
  (2 usage/config, 3 gate, 4 budget, 5 safety refusal, 130 interrupted); JSON errors in machine
  modes.
- **Safety rails**: `--dry-run` plan, `--read-only` (implied by `--existing`), budgets
  (`--max-requests`, `--max-bytes`, `--max-duration`, `--max-cost-usd`), `--idempotency-key`,
  and a preflight (list + tiny write/delete) before any data is uploaded.
- **Config file** with named targets (`oprobe target add|list|show|rm`, `oprobe config
  show|path`); `oprobe run prod` uses target `prod`.
- **Command tree**: `diff` is now `compare A B` (RUNREFs or files); `report` is gone (`runs show
  FILE`), `init` is hidden; `demo`, `analyze`, `explain`, `watch`, `matrix`, `compat`,
  `baseline`, `mcp`, `schema`, `capabilities`, `self-update`, `runs open|export`, `target test`
  and `config edit` are new (see Highlights).

### Trust fixes (breaking)

Places where oprobe could lead to a wrong conclusion. Reports use schema `oprobe.report/3`;
v2 reports are rejected by `oprobe compare`.

- **Retry backoff** is its own `retry` share of operation time (terminal, Markdown, app, JSON
  `stages.shares.retry_pct`, `verbs[].breakdown.retry_ms`) instead of being counted as client time; throttling
  headlines state how much time went to waiting for retries.
- **SLA gate**: `oprobe run` / `tune` exit 3 when the run breaches its SLA — by default more
  than 1% failed operations or any corrupted data (`verdict.sla` in the report). `--sla none`
  disables it; `--max-error-rate`, `--max-throttle-rate`, `--p99-ms` override it. `--fail-on`
  still adds a gate on diagnosis findings.
- **Write chunks**: the tuner no longer recommends chunk sizes OpenDAL raises to the service's
  minimum part size (5 MiB on S3); reports carry `knobs.requested` and `knobs.effective`.
- **Generated code** reproduces exactly the measured layers and parameters (one `ClientStack`
  feeds both the measured operator and `--emit-rust` / `--emit-python`).
- **`r2://` / `minio://`** require `account_id` / an endpoint instead of silently using AWS.
- **Cost** is projected only for recognised cloud endpoints or an explicit price table;
  otherwise `cost.applicable = false` and the section is hidden.
- **Tuner** narrative states the throttling ceiling once, explains the safety margin with
  numbers, no longer writes `scheme = ""`, and prints its report (trial table included) on stdout.
- **`oprobe compare`** (formerly `diff`) lists every configuration change; a different workload or target fails the
  gate (`--allow-workload-change`, `--allow-target-change`), knob changes are an A/B note.
- **Default transport** keeps OpenDAL's reqwest defaults (no connect timeout, unlimited idle
  connections per host).
- **Unknown `[target.options]` keys** are rejected with a "did you mean" suggestion.
- **`--anonymous`** sets each service's own unsigned-access options; unsupported services error.
- **Error classes** cover every OpenDAL error kind; timeouts and connect failures are detected
  from typed errors, not message text.
- Docs: the TLS cipher suite is only reported with `--microscope`.

## v2.0.1 — 2026-11-20

Fixes from a full review of 2.0.0. Some numbers change: see *Measurement changes*.

### Fixed

- **macOS: `oprobe.app` could not be opened.** Opened from Finder, the app runs `oprobe` without arguments, which
  was rejected as a usage error before the window opened. A bare `oprobe` now opens the workbench; CI and the release
  build open the app through LaunchServices and fail unless it stays up. The install docs describe the macOS 15
  Gatekeeper flow for unsigned apps (*Privacy & Security → Open Anyway*).
- **Secrets**: customer-supplied encryption keys (`server_side_encryption_customer_key`, `encryption_key`, …) and
  credentials embedded in URLs (`webdav://user:pass@host`) were written to reports, diff summaries and generated
  profiles. They are now redacted/stripped; `webdav://user:pass@…` maps to `username`/`password` options.
- **Generated profiles** (`tune --emit-profile`) rewrote `${AWS_ACCESS_KEY_ID}` as `${ACCESS_KEY_ID}` and failed to
  load; existing `${VAR}` references are kept, and defaulted or URL-derived options are no longer written.
- **Test data left behind** when the dataset upload failed or was stopped, or when the workbench was quit mid-run:
  uploads observe Stop/Ctrl-C and clean up; quitting the workbench stops the run and cleans up first (up to 30 s).
  An unreachable endpoint (connection refused, DNS) fails in seconds instead of retrying for a minute.
- **False throttling**: "429"/"503" (and "401"/"403" for hints) were matched anywhere in error text, including object
  names such as `obj-00429.bin`; classification now uses the error kind and the HTTP status. New hint for missing
  credentials.
- **Diff gate**: an operation missing from the candidate now fails; throttling is gated on its rate, not only when the
  baseline had none; new open-loop *missed %* check; warnings for closed- vs open-loop, different durations and
  interrupted runs.
- **Tuner**: never recommends a trial that failed the SLA when one passed (and says so when none did); throughput
  counts successful operations only; `Retry-After` is honoured per trial (capped at 60 s, also with `--cooldown 0`)
  and cooldowns can be stopped; `--max-trials` is respected; the cache trial no longer wins just because the test
  dataset fits in the cache.
- **Open-loop writes** could hit the same key concurrently and report false corruption.
- **Workbench**: *Apply to workbench* could apply the last run's settings instead of the tuner's winner; an engine
  panic left the UI stuck in *Running*; keyboard focus was lost when Run turned into Stop; window start-up errors
  were silently ignored (they are now reported and logged); defaults now match the CLI (preset `parquet`, tuner
  5 s trials, 24 trials); inputs have accessibility labels; terminal saves never overwrite files.
- **CLI**: an interrupted `run`/`tune` exits 130 and its report is marked `"interrupted": true`; `oprobe top`
  without a terminal and `oprobe gui` without a display exit 2 with a hint; `-c 0` and `--max-trials 1` are
  rejected; `top`/`gui` accept `--proxy`, `--ca-cert`, `--region` and honour `--color`/`NO_COLOR`.
- A cache-layer bug served the head of an object for a suffix (footer) read and could panic on out-of-bounds ranges.
- Release assets no longer include the WiX debug database.

### Measurement changes

- **Throughput** (ops/s, MiB/s, achieved rate) no longer includes the time spent draining in-flight operations
  after the window closed; values are higher than 2.0.0 reported, and correct.
- **Open loop** queues arrivals that find all workers busy and measures them from their intended start, so
  saturation shows in p50/p99 (2.0.0 dropped them); `missed` counts arrivals that never started.
- **Uploads** with the default client: `send` now ends near the last byte written (it ended before the first), so
  upload time moves from `ttfb` to `send`.
- Requests cut off by a timeout or tail-cut are recorded (with a `cancelled` error) instead of disappearing;
  bodies dropped short of their length are marked.
- Cold/warm: connections are identified by local *and* remote address; a dial that finished before the request was
  ready (hyper's pool race) is counted but not charged to that request; failed sends are not counted as warm.
- Time before your code first reads a response body is *stall*, not *transfer*.
- `Retry-After` in HTTP-date form is understood. Probe clock skew lost a +0.5 s bias.
- Cost: storage and egress are billed per GiB (2.0.0 overstated them by ~7 %); requests that never left the client
  are not billed. GCS batch requests are classified as deletes.
- Long runs use bounded memory (per-second statistics no longer keep a histogram each).

## v2.0.0 — 2026-11-19

oprobe 2.0 is a rewrite. Everything reported is measured per request; nothing is estimated.

### Highlights

- **Request-level white-box tracing of the client you deploy.** Requests go through OpenDAL's own
  HTTP client (reqwest + rustls/aws-lc-rs, configured as OpenDAL builds it), observed through
  reqwest's extension points: every backend request records DNS, TCP, proxy and TLS (when it
  dialed), request send, TTFB, transfer and consumer stall, plus status, connection, cold/warm, bytes
  and the provider's request ID. `--microscope` switches to oprobe's own instrumented connection pool
  for pool queueing, per-dial proxy timing and HTTP/2 stream detail. The observer effect is measured
  (`examples/overhead.rs`) and documented.
- **Exact attribution through OpenDAL.** A scope follows each logical operation through OpenDAL's
  layers and into its background tasks (concurrent readers/writers), and each operation's wall time
  is split exactly into queue / cache / backend / client by sweeping its request intervals.
- **Slow-operation forensics.** The slowest operations keep their full request timelines and
  async call stacks (await-tree, including OpenDAL sub-tasks) captured while in flight.
- **Realistic workloads.** Presets `parquet`, `checkpoint`, `small-files`, `metadata`, `mixed`;
  custom weighted mixes; zipf/hot-set key popularity; closed-loop concurrency or open-loop arrival
  rate without coordinated omission; warmup and time windows; `--existing <prefix>` read-only
  benchmarks of your own data; persisted datasets.
- **Throttle-aware tuner.** Concurrency ladder with 429/503 ceiling detection, binary refinement,
  Retry-After-aware cooldown and an 80 % safety margin, then coordinate descent over the knobs that
  matter for the workload, and a confirmation run. Emits a profile and Rust/Python OpenDAL code.
- **Measured cost model.** Requests are classified by real API (S3, GCS, Azure, B2 conventions)
  into billing classes; usage per operation is projected to your monthly volume for six providers,
  with waste from failed/throttled requests and over-reads and savings from caching.
- **CI gate.** `oprobe diff` checks throughput, per-operation p50/p99 (with noise floors and
  minimum samples), errors, new throttling, integrity, request/read amplification and cost; outputs
  terminal, Markdown, JSON and JUnit; exits 3 on regression.
- **New commands.** `top` / `gui` (the workbench in a terminal / window), `doctor` (step-by-step checks with fixes),
  `probe` (handshake microscope with clock-skew check), `lab` (S3-compatible fault-injection
  server), `cleanup` (sweeper with dry-run), `init`, `report`, `completions`, man pages.
- **Egress proxy support.** `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY` / `NO_PROXY` with HTTP CONNECT
  tunnelling (incl. basic auth) and timed proxy handshakes; `--proxy` / `--proxy none`.
- **Workbench in a window and in the terminal.** `oprobe` with no arguments opens an interactive workbench built
  with Native Shell (NSH): a native window on macOS (AppKit), Windows (Win32/Direct2D) and Linux (GTK 4), or the same
  UI in any terminal (`oprobe top`, also over SSH). Live charts, time breakdown, per-API tables, cost, the slowest
  operation as a request waterfall, the tuner with apply/save, and the endpoint probe. One binary: macOS and Windows
  builds include the window (`.dmg`, `.msi` with a Start menu entry); Linux server packages stay headless and a
  `oprobe-desktop` tarball carries the window.
- **Two-layer architecture.** OpenDAL and its own HTTP client for measurement; NSH for every UI.
- **Native distribution.** Release archives named `oprobe-<version>-<target>`, static Linux musl
  builds, `.deb`, `.rpm`, macOS universal binary and `.pkg`, Windows `.msi` (x64 and ARM64),
  Homebrew formula, Scoop manifest, checksum-verifying install scripts, `SHA256SUMS`.

### Known limitations

- The macOS `.pkg`/`.dmg` and Windows `.msi` are not yet signed with a developer certificate: macOS asks to confirm
  on first open, Windows SmartScreen asks to *Run anyway* (see `docs/install.md`). Homebrew, Scoop, the install
  scripts and `cargo install` are unaffected.
- With OpenDAL's own client (the default), time spent waiting inside reqwest's pool for an idle connection is part
  of TTFB, proxy CONNECT is reported together with TCP to the proxy, and wire bytes and the TLS cipher are not
  available; `--microscope` measures all of these with oprobe's own pool.
- Observer effect: on tens of thousands of tiny requests per second over loopback, tracing costs up to ~10–18 %
  throughput; on real storage latencies it is negligible (`examples/overhead.rs`, `docs/metrics.md`).

### Breaking changes

- Report schema is now `oprobe.report/v2`; v1 reports are rejected by `oprobe diff` with a clear
  message. Re-create baselines with v2.
- Profile format changed (`[target] url`, `[workload] preset/duration/warmup/mix/dataset`,
  `[knobs]`, `[sla]`, `[cost]`). See `docs/workloads.md` and `oprobe init`.
- `serve-s3` is now `lab` (alias kept), `net-probe` is now `probe`, `tui` is now `top` (alias kept).
- Exit code for gate failures is 3 (was 2).

### Fixed (from v1)

- Secrets passed via environment variables were copied into profiles and JSON reports; option
  values with secret-like keys are now always redacted and emitted profiles use `${ENV}`.
- Stage timings were global sums divided by request counts; HTTP/2 TTFB used a connection-wide
  write timestamp; the "multipart merge" stage timed the entire upload for single PUTs; tracing was
  lost inside OpenDAL's concurrent sub-tasks. All replaced by per-request measurement.
- The auto-tuner fabricated synthetic "throttled" trials on errors; trials are now always real.
- Cost projections relied on invented scaling factors; now based on measured per-op usage.
- Release artifact names embedded the `v` tag prefix and lacked native packages.

## v1.0.0

- Pure-Rust CLI (`run`, `tune`, `diff`, `net-probe`, `tui`, `serve-s3`) on Apache OpenDAL 0.59.

## v0.1.0

- Initial prototype.
