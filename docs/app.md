# The app

`oprobe` with no command opens the app, built on [Native Shell (nsh)](https://github.com/longbridge/nsh):
a native window when there is a display, the same app in the terminal otherwise (also over SSH).

```bash
oprobe          # the app
```

| Where | Drawn with | Comes with |
|---|---|---|
| macOS 14+ | AppKit, Core Animation, CoreText | the `.pkg`, the `.dmg` (`oprobe.app`), the macOS archives |
| Windows 10 1809+ | Win32, Direct2D, DirectWrite | the `.msi` (Start menu entry), the Windows archives |
| Linux (GTK 4.14+) | GTK 4, Pango | `oprobe-desktop-<ver>-x86_64-unknown-linux-gnu.tar.gz`, or `cargo install` with `--features gui` ([install](install.md#from-source)) |
| any terminal | the nsh terminal backend | every build except the CLI-only archives |

Linux packages for servers (`.deb`, `.rpm`, the static musl archives) have the app in the
terminal and need no GTK. The CLI-only archives (`oprobe-cli-…`, `install.sh --cli`) have no app
at all.

The app has no logic of its own: it calls the same service layer as the CLI (`run`, `prove`,
`show`), so a run started in the app is a run in `oprobe show --list`, and the reverse.

## The window

![The Profile page of `oprobe demo`](images/app-profile.png)

![The proof on the Operator page: before is blue, after is orange](images/app-prove.png)

The window works like other professional tools on your platform (design:
[app-native](design/app-native.md)):

- **Sidebar**:
  - Lists the runs, newest first, grouped under their operator. Each row shows the verdict, the
    run's short id, the preset, when it ran, and its goodput and p99.
  - Runs started from the app, the CLI or another window show up here: the app watches the
    run store and lists a new run within a second.
  - A run with a finding to work on shows its **case**: found, proving, proved, not holding,
    saved, verified or in production (see [Cases](#cases)).
  - A running job is the first row, with its progress.
  - Click a run to show it. With ⌘ (macOS) or Ctrl held, a click adds or removes a run; with
    Shift held, it extends the selection.
  - The runs are one list for the keyboard (one Tab stop) and for screen readers (a list of
    options, the selected ones said so, the row under the cursor read out as it moves): ↑ / ↓
    move the selection, Shift+↑ / ↓ extend it, Home / End go to the ends, typing a run's short
    id, operator or preset finds it, Return opens it, Shift+F10 or the Menu key opens its menu,
    and Delete (⌘⌫ on macOS) asks to delete the selection. After a menu, an alert or a dialog
    closes, the keyboard is back on the list. The operators' names are headings.
  - The selection looks like the platform's: filled with the accent on macOS (grey while the
    list or the window is not active), a subtle fill with an accent mark on Windows and Linux.
  - Two or more selected runs show **Compare**.
  - Secondary-click a run for its menu: Open, Compare With Selected, Prove…, Copy Run ID,
    Copy Command and Delete…. The row the menu acts on is outlined while it is open.
  - Drag the sidebar's edge to resize it. Its width, whether it shows, the page (Profile or
    Operator), the run selected last and the window are restored at the next start: on macOS
    and Windows its size and position, on Linux its size and whether it was maximized.
  - On macOS it is drawn on the window's sidebar material, on Windows 11 on Mica; elsewhere it
    has its own colour.
- **Title**: the window's title names the selected run and its operator (`ID — OPERATOR —
  oprobe`), or the runs compared.
- **Toolbar**: it sits in the title bar, at the platform's height. It holds the run's id and
  operator, the **Profile / Operator** switch, **New Run** (＋), and **Run Again** ▶, which
  becomes **Stop** ■ while a job runs. On Windows and Linux it also holds the main menu (⋯ or ☰),
  which opens under its button: New Run…, Open Run File…, Show/Hide Sidebar, Enter (Exit) Full Screen,
  Preferences (Settings on Windows), the documentation, About oprobe, and Quit (Exit on
  Windows). F10 opens it from the keyboard and F1 opens the documentation.
- **Menus**: on macOS the menu bar holds oprobe, File, Edit, Run, View, Window and Help. Every
  item, the system's own (Undo, Quit, …) included, is in the app's language. Window is the
  system's (it lists the open windows), File ▸ Close Window (⌘W) closes the window in front and
  View ▸ Enter Full Screen says Exit Full Screen while the window is full screen. On Windows and
  Linux the same menus' shortcuts work under the hidden title bar. Shortcuts that a text field
  also uses (Delete, ⌘⌫) are left to the field while you type, and the menus' actions wait while
  a dialog is open. Context menus show a symbol beside each item.
- **New Run** (mod+N) is a dialog: the operator (a URL, an `op.toml`, a configured name) with a
  **Choose** pop-up that lists the lab's scenarios, the operators of your config file
  (`[operators.NAME]`), the `op.toml` files you ran before and **Choose op.toml…**; the workload
  (a pop-up of their names: Small files, Large objects, …); the duration, the concurrency (a row
  of its own) and an optional read-only **Existing prefix**. The labels wrap rather than clip at
  a large text size. The operator field has the focus when it opens,
  Return anywhere presses the default button and Escape cancels. A `lab://` run starts at once;
  a real target is **planned first**: **Review Plan** shows what the run will write, read and
  delete (and under which prefix), how long it takes and the budgets that stop it, and only then
  does the button become **Run**. Changing the form drops the plan.
- **Run Again** (mod+R) repeats the selected run as it ran: its operator, its whole workload
  (the open-loop rate, the dataset, the seed, the key popularity, …) and every operator value
  the run set on top of its operator (the `op.toml` file or the configured operator is read
  again; for a URL, what is not the default of the URL). A `lab://` run starts at once. A real
  target opens New Run on its plan: the fields show the run's operator, workload, duration,
  concurrency and existing prefix, and **Runs again as** shows the command of the run the form
  will start, as it stands now. Change the duration, the concurrency or the prefix and only
  that changes. Choose another workload and the operator's values stay (its endpoint, its
  layers: the run still goes where it went), while the rate, the dataset and the seed of the
  old workload go. Choose another operator and it is a new run, with nothing carried over.
  Secrets are never stored in a run: they come from the operator's file, the config file or
  the environment, as for any run. On a production trace, Run Again is **Reproduce** (below).
- **Opening a file** (`.oprobe`, a trace, a report): a file is read as untrusted input. A run
  file may hold blocks of at most 256 MiB, decompress to at most 4 GiB and its rows may take
  at most 4 GiB of memory (about nine times the default cap of a million rows); a file beyond
  that, or one that claims more than it holds, is refused with an error, never opened halfway.
- **Settings** (mod+,): the language, where runs are stored and the config file. Each change
  applies at once. On macOS it is a window of its own; on Windows and Linux a preferences dialog
  with a close button; in a terminal a dialog.
- **About oprobe**: the version and links (the system's About panel on macOS).
- **Delete** asks first with the system's alert (Cancel is the default button), then selects the
  run beside the deleted one. The runs go to oprobe's trash (`<data>/trash/`), not away: **Undo**
  in the notice bar, or Edit ▸ **Undo Delete** (mod+Z), brings them back. Once
  the notice goes, the folder goes on to the system's trash where there is one; oprobe's trash
  is emptied after a week. `oprobe show --rm` in the CLI still deletes for good.
- **Quitting** (⌘Q, Ctrl+Q, Exit, or the window's close button) while a run or a prove goes on
  asks first: **Stop and Quit** stops it, or Cancel keeps it running. The app then waits for
  the job to remove its test data, showing what it is doing and for how long, and quits by
  itself when that is done. It waits 60 s at most (an abort of a multipart upload may take
  30 s to give up on a service that does not answer, and the cleanup gets as long again).
  Past that it says which job was left and that objects under its `oprobe-run-…/` prefix may
  remain on the target (the next run against the same target removes them), and offers
  **Quit Anyway**; the same line goes to the log file. In a terminal, Ctrl+C waits the same
  way and prints what was left; a second Ctrl+C leaves at once.
- **Signals.** SIGTERM (`kill`, a logout), SIGHUP (the terminal or SSH session closed) and SIGINT
  stop the app the same way, in a window and in a terminal: the jobs stop and remove their test
  data, then the app exits with code 130. A second signal leaves at once.
- **A bucket's address**: drag a bucket's or prefix's link out of a browser (a bucket's page
  in the S3 or GCS console, or an `https://BUCKET.s3.amazonaws.com/…` or Azure Blob address) onto the window: New Run
  opens on its storage URL (`s3://BUCKET/PREFIX`) and plans it. A link that names no bucket
  opens nothing.
- **Run files**: open a `.oprobe`, `.prove.json`, report `.json` or `op.toml` file with File ▸ Open Run File… (the
  system's open dialog, filtered to those types), drop it on the window (the window is outlined
  while a file is dragged over it; a file that arrives as data, such as a mail attachment, is kept
  under `<data>/received/` and opened from there, and a Windows share `file://server/share/…`
  opens as `\\server\share\…`), or double-click a `.oprobe` / `.json` file: `oprobe.app` (macOS), the `.msi`
  (Windows) and the Linux desktop archive's `.desktop` entry and MIME type
  (`application/x-oprobe-run`) register `.oprobe` files, and run `oprobe FILE`, which opens the
  file in the app. The archives and the `.deb` / `.rpm` register nothing. A run file opened from
  outside the store is listed in the sidebar beside the stored runs for the session, so it
  selects and compares like them: ⌘-click a production trace taken before a rollout and one
  taken after, or a trace and the run that reproduced it, for **Compare**.
- **Progress**: a running job shows its progress on the Dock or taskbar icon. The first run or
  prove asks the system for leave to notify. When a job ends while the window is in the
  background, a notification says so, the Dock icon or taskbar button asks for attention, and
  the app's badge counts the jobs that ended unseen until the window comes back to the front.
  Click the notification, or its **Show** button, to open the result: the run, or the proof.
- **Loading**: a run or a comparison that takes longer than 150 ms to read keeps the page you
  were on, dimmed, with a progress indicator; a quick one just shows.
- **Accessibility**: messages in the notice bar are read out by screen readers; sections are
  headings, the toolbar is a toolbar, the comparison and the per-operation numbers are tables, and
  meters and the job's status are progress bars; control heights (32 pt on Windows, 34 pt on
  Linux) grow with the system's text size; the dimming behind a dialog is black (none on macOS); the dialogs appear without a fade when reduced motion is on.

**Profile.** One run, from the verdict down to the raw numbers:

- **The numbers**: goodput, bandwidth, p50 / p99 / p99.9, failed operations (per operation) and
  throttled requests (per request), with how many operations and requests were measured.
  A **Read these numbers with care** note comes first when the client was saturated, the run is
  partial, open-loop arrivals started late, or too few operations were measured.
- **Findings**, each with its remedy and the evidence it rests on (below). Its named values are
  labelled in the app's language and formatted like the tiles (`9.87 ms`, `2.60 %`). **Show N
  examples** expands the waterfalls of the operations that show the problem, and **Show all in a table**
  lists every row it was made from in the [evidence table](#the-evidence-table).
- **Where the time went**: the stage split of every operation, and of each verb with its
  operations per second, MiB/s, requests per operation and, when any, its throttled share.
- **Requests by API**: for each S3 API, the request count, the status codes, TTFB p50 / p99,
  total p50 / p99 (the same statistics as `oprobe show`) with a bar of the p50 inside the p99,
  scaled to the slowest API, bytes down / up and connection reuse. For a run that wrote in
  parts, a **Writes** line gives the multipart part size OpenDAL used (with the requested chunk
  and the service's limits when it was clamped) and the parts uploaded with their mean size.
  Click an API to list its requests in the [evidence table](#the-evidence-table), slowest first.
- **Retries and failures**: retries, time spent waiting between attempts, 429 / 503 responses,
  the longest `Retry-After`, other errors and failure classes.
- **The slowest operations** as a request waterfall. Each request is on a shared time axis,
  labelled with its connection (`conn#3 warm`, `conn#4 cold`: dialled for it) when one was
  observed, and coloured by stage, the body's wait for the consumer (stall) its own segment; the wait before a
  retry is drawn as a line in the retry colour. Hovering or focusing a request reads out its stages and,
  when recorded, the provider's error code (`SlowDown`), `Retry-After`, tail-cut / incomplete body status, the connection's rtt,
  min rtt and retransmits, `Server-Timing`, HTTP/2 active
  streams, when the upload reached the kernel and was acknowledged, the CDN cache status, the
  region and the request ID ([request signals](reading-the-profile.md#request-signals)). An operation whose
  async call stack was captured has **Async call stack while in flight** under it, closed until
  clicked.
- **Operations and requests** (open on demand): the [evidence table](#the-evidence-table) of the whole run.
- **Timeline**, with a verb filter above it (All verbs, or one verb):
  - goodput (successful operations) with the attempted rate, failures included, as a faint line
    behind it, and the intervals with throttled responses or failed operations shaded;
  - p50 / p99 / p99.9; an interval with too few operations for a quantile (fewer than
    10 / (1 − q): 1 000 for p99) draws it faint and dashed, and the readout says so
    (`n=12, too few for p99`);
  - throughput: MiB per second read and written, interval by interval (the bandwidth tile over
    time);
  - requests per second (retries included);
  - **Problems per second**, on its own axis and only when any happened: the retries, the
    throttled responses and the failed operations per second (on the requests' axis a few
    retries would be flat at zero; here one 429 does not look like a thousand either);
  - the number of requests in flight, with the connections dialed in each interval (churn
    behind a latency spike) and, faint, the client's CPU in cores busy (its saturation over
    time).

  Throughput, requests, problems and in-flight are not split by verb: with a verb chosen they
  say "all verbs". Every chart ends where the measured window ends, as the tiles do: what
  operations did while draining after the window is in the totals, not in a chart. A legend lists
  only the series that are not zero throughout.
- **Latency distribution**: a tail plot, the share of operations slower than each latency on
  log axes (latency across, 100 % down to 0.01 % up the side), with p50, p99 and p99.9 marked,
  so the tail gets as much room as the body. It is drawn from every row when no row was sampled
  away, else from the run's latency histogram, which counts every operation. With a verb chosen
  (and no range), it is that verb's.
- **Heatmap**: operations by start time and latency, in fine rows (1-1.5-2-3-5-7 per decade, the
  slowest row closed at the next step) when every row was kept, with a colour key from the fewest to the most operations in a cell. Click a cell to list its
  operations in the [evidence table](#the-evidence-table).
- **Connections** (behind a disclosure on a run with no finding and no failed dial): the
  connections dialed, each count with its window (`28 during warm-up · 1
  in the window`), failed dials, reuse, the protocols used, TLS, the proxy, peak requests in
  flight, each dial phase's p50 / p99 (DNS, TCP, proxy CONNECT, TLS), and whether the network or
  the server is the limit: the kernel's minimum round trip (the network's) and its smoothed
  round trip p50 / p99 — on a fast network the smoothed one includes the server's delay and
  delayed acknowledgements, and the app says so when it is far above the minimum —, the
  connections that retransmitted, the share of sending time limited by the receive window or
  the send buffer, the delivery rate, the TLS handshakes (resumed share, HelloRetryRequests)
  and the cold start (the warm-up dials' connect time and the first operations' latency).
- **Details** (open on demand):
  - bytes asked for against bytes moved: read, write and request amplification, cache hits,
    and the bytes on the wire (in / out, from the kernel's counters) when they were measured;
  - the hottest keys, object sizes (as ranges: `0 B`, `4 KiB – 64 KiB`, …; only reads and writes
    that moved their data have one), prefixes, the first
    read and re-reads of a key, and server addresses, each with its share of the requests (with
    a bar), its throttled share, error share and p99 (a column no row has is left out: hot keys
    carry their share of the throttling only).
- **Run setup** (open on demand): target, workload, load, dataset, mix, the write path, seed, the client (CPU and
  scheduling lag), the share of trace rows kept, and the `oprobe run …` command that runs it
  again.

**A time range.** The timeline charts and the heatmap share one time cursor: hovering one shows
the time on all. Drag across any of them to select a range, shaded on every time chart. The key
numbers, the requests by API, the verbs, the distribution, the slowest operations, the evidence table, where the
time went with its slowest 1 %, and the hottest keys under Details then show that range, recomputed from the trace rows (an operation counts in the range it started in, a
request in the range it was sent in); when the run kept only a share of its rows, the range says
so and weights each row by the operations it stands for. Escape, a double-click on a chart or
**Clear** drops the range. `oprobe show RUN --since 3s --until 8s` prints the same range.

### The evidence table

Every operation and request the run kept, however many: when it started, the verb or the S3 API, the
key, how long it took, its time to first byte, its bytes, its attempts and its status.

- Click a column's title to sort by it, and again to turn the order round.
- Choose operations or requests, and all, the failed, the throttled, the retried or those that
  opened a new connection (those of the warm-up too, with a start below zero); type a part of a
  key to keep the keys that hold it.
- Press a row to see its operation request by request, under the table.
- The count above says how many rows there are and, when the run kept only a share of them, that
  share: the slowest row of a sample need not be the slowest of the run.

A finding, an API, a heatmap cell and a selected time range each open it on their own rows.

### Terms in place

Rest the pointer on a key number's name, a stage or a finding's title (dotted underline) to read what
it means; in a terminal, give it the focus. Screen readers read it as the hint. They are the
[glossary](concepts.md#glossary)'s lines, in the app's language.

Every chart has the Image role and a label that summarises it for screen readers.

Each finding carries the evidence it rests on:

| Finding | Evidence |
|---|---|
| `throttling` | the share throttled at each number of requests in flight, with the fitted limit's interval shaded, and the requests served per second at each (as a share of the most): it stops rising at the limit |
| `key_limit`, `repeated_reads` | the hottest keys, each with its share of all requests and, beside it, of all throttling (a key limit: a key with a fifth of the requests and most of the throttling) |
| `small_ranges` | bytes asked for against bytes downloaded, and requests per operation |
| `rate_limit` | throttled responses per second |
| `bandwidth_cap` | bandwidth (MiB/s) over the run |
| `tail_stragglers`, `hung_requests` | the latency tail plot, with p50, p99 and p99.9 marked |
| `errors` | failed operations per second |

When the application [labels](embedding.md#labels) its work, **Units of work** comes right after the findings: how long a unit takes, what it waits for, and
the order of the operations in one, with the reads that waited for another read marked. One chart over time says how many units are in
progress and what they wait for: the storage, a retry, or the application itself; under it, whether one starts when another is
done or at a time of its own, which is how a replay runs them.

Below the findings, the charts that explain a run ([what each says](reading-the-profile.md#what-the-charts-say)):
the operations in each stage over time and where each latency band's time goes; behind **What more
load and larger requests buy**, throughput and TTFB against the requests in flight, and wait and
transfer by request size; and under Connections, the busiest connections as lanes. They work on production traces too, and follow a selected time range.

**Operator.** At the top, the prove under way (its step, its pairs and **Stop**) or the last one's
verdict with its interval, the button that saves the change, and the evidence. Then the run's layer stack beside each finding's remedy, with what each layer did in the
run. **Prove** with nothing chosen proves the whole operator, as `oprobe prove RUN` does: it shows
the step it is at, then a step-by-step chart of goodput and p99 with what was kept or dropped and
why, each stage's time before and after, and each step's sizing curves (the objective, and what it
cost the other metric). A finding's **Prove** (and
**Prove this remedy** in Profile; the CLI's `oprobe run … --prove` does the same right after a run) proves that finding as its `next` command (`oprobe prove RUN CODE`, with its objective) does: prove
sizes the remedy from the run (a limit from the fitted throttling limit, say) and then proves
it. Toggle a layer or change a value (a limit, a chunk size) yourself and **Prove** proves your
change with the values you set. The trials stream in live and their A/B pairs are drawn as they
converge at the top of the page: each pair's change as a dot, the running estimate with its 95 % interval narrowing,
and the noise floor around no change, until the sequential test decides: **improved**,
**trade-off** (improved at a cost the notes name), **worse** or **inconclusive**. Below, A's and B's latency tails, each pooled over all its
trials, on one chart. **Copy** puts the winning diff (Rust or TOML) on the clipboard; when
the run came from an `op.toml` file, **Save to op.toml** writes the proven change back to it in
place (preserving credentials and `${ENV}` references). The notice then offers **Run With
Saved Operator**: New Run on the saved file with the run's own workload (the run itself keeps
the operator it ran with). When that run ends it opens beside the run it was proved on, and
Compare says what the prove expected and what this run observed. A change that needs
`TailCutLayer` warms up for 2 s, so the layer has its first samples, in that run as in the
trials.

On a **production trace** without a recorded workload there is nothing to run trials on, and **Reproduce This
Workload** takes Prove's place. It opens New Run on a run like the trace's: its operation mix, the sizes it read in ranges and wrote, its hot keys (as
`hotset:F/P`, when the trace showed a hot key), its concurrency and object size, the command
the trace's finding names (`oprobe show FILE`). The operator is empty: the run writes, so name a test bucket of the same
service, not the one recorded. A real target is planned first, as any run of one. When that run ends it opens beside the trace in Compare, which marks each of the trace's findings as reproduced or not
(✓ / ✗), and says what to raise when one is missing. Prove on the run once it reproduces the
trace's problem.

**Compare.** Two runs, or the operators of one multi-operator run, side by side: goodput,
bandwidth, requests per second, latency p50 / p99 / p99.9, failed operations, retries and
throttled responses per second (runs of different lengths compare), the stage split and the findings of each, with their goodput, p99 and requests per
second over time and their latency tails drawn on one chart each, and each backend API's
requests and TTFB p99 in every run. Shares (errors, throttled) change by percentage
points. The changes are shown in a neutral colour, never as better or worse: each column is a
single run, and its difference includes run-to-run noise. To measure a change, prove it.

## Cases

A finding is the unit of work. Its run's **case** goes *found → proved → saved → verified*, and
on to *improved in production*; *not holding* when the prove found no gain, the verifying run
fell short of the proof, or production did not get better with the change. The sidebar shows each run's state, and a line at the top of Profile
says what it stands on, with the button of the next step (**Prove**, **Save**, **Run With Saved
Operator**, or **Reproduce** for a production trace). While a prove goes on, both say so, and
**Show Proof** goes to it:

- **Prove** a finding on the Operator page. A `lab://` prove starts at once; on a real target a
  sheet shows core's plan first, as New Run's does (trials at most and the ETA, what they write and
  read, as `oprobe prove --dry-run`), and **Prove** in it starts the trials.
- **Save** the proven change to its `op.toml` (or Save As…): the case is *saved*.
- **Run With Saved Operator** stays on the case for as long as the change is saved: it runs the
  saved file on the run's workload and opens the two runs side by side. Its result is stored on
  the case: *verified*, or *not holding*. A run that cannot tell (its client stood still, or it
  fell short by no more than one run varies) leaves the case as it is: run it again.
- **After deploying it**, open the trace the run replayed and one that
  [oprobe-trace](embedding.md) saved with the change deployed, and select both: Compare says
  whether production got better, did not change, got worse, or cannot be compared, and why. The
  case follows by itself: *improved in production*, or *not holding* with what to do next. It is
  what was observed, not a proof: whatever else changed in between is in it.

The CLI reads the same case: `oprobe show RUN` prints it, and `-o json` (and `show --list`)
carry it as `case`.

Compare orders the runs by time, oldest first, whichever order you selected them in: the first
is the baseline the others are measured against.

## Language

The app speaks **简体中文** and **English**. It follows the system locale (a `zh` locale selects
Simplified Chinese, Traditional Chinese locales included: `zh-Hant`, `zh-TW`, `zh-HK` and `zh-MO`
read the Simplified catalog) and a setting in the app overrides it. In Chinese, the headline names the run's findings
and each finding says what it means in Chinese before core's cause (whose numbers stay as
measured). The CLI, the JSON output and the run files are English only.

## Keys

`mod` is ⌘ on macOS and Ctrl elsewhere (and in a terminal). Most terminals cannot send Ctrl with a
digit, a punctuation mark or Shift: those keys have an Alt form there, which its menu shows.

| Keys | Does |
|---|---|
| mod+N | New Run… |
| mod+K | Find: a finding of this run, a command or a run; Return goes there |
| mod+O | Open Run File… |
| mod+R | Run the selected run again |
| mod+. | Stop the running job |
| mod+shift+P | Prove (your change, else the chosen or top finding's remedy) |
| mod+1, mod+2 | Profile, Operator |
| Alt+1, Alt+2 (terminal) | Profile, Operator |
| Alt+S, Alt+P, Alt+C (terminal) | The sidebar, Prove, Copy the run IDs |
| Alt+. , Alt+, (terminal) | Stop, Settings |
| ← →, Shift+← →, Return (time chart focused) | Move the time cursor; select a range |
| ← → ↑ ↓, Return (heatmap focused) | Move between cells; open the cell's operations |
| ctrl+⌘+S (macOS), mod+shift+S | Show or hide the sidebar |
| mod+shift+C | Copy the selected run IDs |
| ⌘⌫ (macOS), Delete | Delete the selected runs (asks first; Undo brings them back) |
| mod+Z | Undo the last delete (while its notice shows) |
| Shift+F10, Menu | The menu of the run under the cursor |
| ↑ ↓, Shift+↑ ↓, Home, End, letters | Move, extend and find in the sidebar's list |
| mod+, | Settings |
| F11 (Windows, Linux), ctrl+⌘+F (macOS) | Full screen |
| Ctrl+Q (Linux), ⌘Q (macOS) | Quit (asks first while a job runs) |
| ⌘W (macOS) | Close the window in front |
| F10 (Windows, Linux, terminal) | The main menu |
| F1 (Windows, Linux) | The documentation |
| Ctrl+C (terminal) | Quit (stops a job and cleans up first) |

## Without a display

Over SSH or in a container the app opens in the terminal. It draws in the terminal's own colours: it
asks the terminal for its background (a terminal that does not answer costs half a second at the
start, and gets reversed video for what is selected), takes the number of colours from `COLORTERM` and
`TERM`, and shows none with `NO_COLOR`. A terminal has no file dialog: Open Run File and Save As ask
for a path. Where neither works (no terminal, a
pipe), use the CLI: `oprobe run`, `oprobe show`, `oprobe prove` print the same profile as text or
JSON.
