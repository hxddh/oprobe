#![cfg(feature = "app")]
//! The app on the real nsh engine (headless), driving the real service layer against the
//! local lab: the window's structure in both languages, a run started from New Run streaming
//! into the sidebar and opening in Profile, a layer toggled and proved in Operator, Compare
//! and Delete (to the trash, with Undo) from a run's context menu, the menu shortcuts, the
//! language set in Settings and remembered, the sidebar as a keyboard listbox, New Run planning
//! a real target first, quitting during a run (the wait for its cleanup, and what is said when
//! that wait gives up), and the platform branches run as macOS and as
//! Windows (menus, shortcuts, Settings, alerts, button order). Each test has its own data
//! directory; tests run one at a time (the launch options are process-wide). Waits are bounded
//! only to fail instead of hanging; nothing asserts on wall-clock time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use nsh_core::desktop::DesktopCommand;
use nsh_core::element::DialogButtonStyle;
use nsh_core::notifications::NotificationCommand;
use nsh_core::platform::{Idiom, Locale, LocaleSettings, Os};
use nsh_engine::{EngineConfig, Environment, Points, Root, Size};
use nsh_testing::{DialogAnswer, DragOptions, Headless};
use oprobe::app::{App, Cancel, EventSink, RunOutcome, RunRequest, WorkloadInput};
use oprobe::store::Paths;

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Long enough for a debug build to finish a lab run or a short Prove on a busy machine.
const LONG: Duration = Duration::from_secs(300);

struct Ctx {
    _lock: MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
}

impl Ctx {
    fn new() -> Self {
        let lock = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let cx = Self { _lock: lock, dir };
        cx.launch(None);
        cx
    }

    fn paths(&self) -> Paths {
        Paths {
            config_file: self.dir.path().join("config.toml"),
            data_dir: self.dir.path().join("data"),
        }
    }

    fn launch(&self, open: Option<String>) {
        oprobe::ui::set_launch(oprobe::ui::Launch {
            paths: Some(self.paths()),
            open,
            ..Default::default()
        });
    }

    /// Start the app so that reading a run waits while `hold` is true (a slow disk).
    fn start_holding_reads(&self, hold: &std::sync::Arc<AtomicBool>) -> Headless {
        oprobe::ui::set_launch(oprobe::ui::Launch {
            paths: Some(self.paths()),
            hold_reads: Some(hold.clone()),
            ..Default::default()
        });
        self.start()
    }

    /// Start the app so that quitting gives up on the jobs it stops at once.
    fn start_giving_up_at_once(&self) -> Headless {
        oprobe::ui::set_launch(oprobe::ui::Launch {
            paths: Some(self.paths()),
            stop_grace: Some(Duration::ZERO),
            ..Default::default()
        });
        self.start()
    }

    /// Profile a short lab workload with the service layer directly; the run's id.
    fn seed(&self, operator: &str) -> String {
        let app = App::new(self.paths());
        let req = RunRequest {
            operators: vec![operator.to_owned()],
            workload: small(),
            ..Default::default()
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        match rt
            .block_on(app.run(req, EventSink::silent(), Cancel::new()))
            .unwrap()
        {
            RunOutcome::Run(set) => set.runs[0].run_id.clone(),
            RunOutcome::Plan(_) => unreachable!(),
        }
    }

    /// Give the one stored prove the verdict `v`.
    fn store_verdict(&self, v: &str) {
        let runs = self.paths().data_dir.join("runs");
        let file = std::fs::read_dir(runs)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.to_string_lossy().ends_with(".prove.json"))
            .expect("a stored prove");
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        json["verdict"] = v.into();
        std::fs::write(&file, serde_json::to_vec(&json).unwrap()).unwrap();
    }

    fn start(&self) -> Headless {
        self.start_in(Locale::EN_US)
    }

    fn start_in(&self, locale: Locale) -> Headless {
        self.start_on(Os::Linux, locale)
    }

    /// Start the app when it remembers the sidebar hidden.
    fn start_without_sidebar(&self) -> Headless {
        let mut app = Headless::start(self.config(Os::Linux, Locale::EN_US)).unwrap();
        app.wait_for("id:sidebar-show").unwrap();
        app
    }

    /// The app, as soon as its window shows. The run it opens at start still loads off the
    /// app's thread: nothing waits for it here, and a menu shortcut may be pressed at once
    /// (the menu bar is no longer rebuilt when the run has loaded; 9.2's tests waited for
    /// that rebuild, which lost a shortcut pressed across it).
    fn start_on(&self, os: Os, locale: Locale) -> Headless {
        let mut app = Headless::start(self.config(os, locale)).unwrap();
        app.wait_for("id:sidebar").unwrap();
        app
    }

    /// Start the app on `os` in an environment `env` changes (notifications, dark mode).
    fn start_with(&self, os: Os, env: impl FnOnce(&mut Environment)) -> Headless {
        let mut config = self.config(os, Locale::EN_US);
        env(&mut config.environment);
        let mut app = Headless::start(config).unwrap();
        app.wait_for("id:sidebar").unwrap();
        app
    }

    /// The app in a window `width` points wide.
    fn start_wide(&self, width: f32) -> Headless {
        let config = self.config(Os::Linux, Locale::EN_US);
        let mut app = Headless::start(config).unwrap();
        app.wait_for("id:sidebar").unwrap();
        // The app opened its window at its own size.
        app.set_viewport(Size::new(Points(width), Points(800.0)))
            .unwrap();
        app
    }

    fn config(&self, os: Os, locale: Locale) -> EngineConfig {
        let viewport = Size::new(Points(1360.0), Points(900.0));
        EngineConfig {
            viewport,
            data_dir: Some(self.dir.path().join("app")),
            environment: Environment {
                window: viewport,
                os,
                idiom: Idiom::Desktop,
                locale,
                locale_settings: LocaleSettings::of(locale),
                ..Environment::default()
            },
            ..EngineConfig::new(Root::of::<oprobe::ui::App>())
        }
    }
}

fn small() -> WorkloadInput {
    WorkloadInput {
        preset: Some("small-files".into()),
        objects: Some(4),
        object_size: Some("16KiB".into()),
        concurrency: Some(2),
        duration: Some("400ms".into()),
        warmup: Some("0s".into()),
        ..Default::default()
    }
}

/// Whether a view `sel` (a selector: `id:`, `role:`, `text:`) is on screen.
fn has(app: &Headless, sel: &str) -> bool {
    app.screen().matches(sel).unwrap_or(false)
}

/// Wait until the wall clock is past the second run `id` is stamped with
/// (`YYYYMMDD-HHMMSS-tag`), so that a run started next sorts after it.
fn next_second(id: &str) {
    let stamp = &id[..15];
    loop {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let secs = now.as_secs() as i64;
        let (y, m, d) = civil(secs.div_euclid(86_400));
        let r = secs.rem_euclid(86_400);
        let cur = format!(
            "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
            r / 3600,
            r % 3600 / 60,
            r % 60
        );
        if cur.as_str() > stamp {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(
            1_000 - u64::from(now.subsec_millis()),
        ));
    }
}

/// The civil date of a day number since 1970-01-01 (Howard Hinnant's algorithm).
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn wait_long(app: &mut Headless, sel: &str) {
    app.wait_for_within(sel, LONG)
        .unwrap_or_else(|e| panic!("{sel}: {e}\n{:?}", app.screen().texts()));
}

/// Wait for the first of `sels` to show (an id selector takes no pattern); its index.
fn wait_any(app: &mut Headless, sels: &[&str]) -> usize {
    let until = std::time::Instant::now() + LONG;
    loop {
        if let Some(i) = sels.iter().position(|s| has(app, s)) {
            return i;
        }
        assert!(
            std::time::Instant::now() < until,
            "none of {sels:?} showed\n{:?}",
            app.screen().texts()
        );
        app.idle(Duration::from_millis(100)).unwrap();
    }
}

/// Choose a language in Settings (opened with its shortcut, closed with Done).
fn choose(app: &mut Headless, lang: &str) {
    app.press_key("ctrl+,").unwrap();
    app.wait_for("id:settings-dialog").unwrap();
    app.press(&format!("text:{lang}")).unwrap();
    app.press("id:dialog-done").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
}

#[test]
fn the_window_reads_in_both_languages() {
    let cx = Ctx::new();
    let id = cx.seed("lab://demo");
    cx.launch(Some(id.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    // The sidebar lists the run under its operator; the toolbar titles it.
    wait_long(&mut app, &format!("id:run-{id}"));
    wait_long(&mut app, "text:lab://demo");
    wait_long(&mut app, "text:Where the time went");
    assert!(app.shows(&id), "the toolbar's title is the run's id");
    assert!(app.shows("Goodput"));
    // Profile and Operator by their shortcuts (mod is Ctrl on Linux).
    app.press_key("ctrl+2").unwrap();
    wait_long(&mut app, "id:operator");
    app.press_key("ctrl+1").unwrap();
    wait_long(&mut app, "id:profile");
    // New Run is a dialog, cancelled with its button.
    app.press("id:new-run").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    app.press("id:dialog-cancel").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
    choose(&mut app, "简体中文");
    wait_long(&mut app, "text:时间花在哪里");
    assert!(app.shows(&id), "ids stay as they are");
    // 10.0 P4: the headline is Chinese too (9.x showed core's English sentence).
    let en = App::new(cx.paths())
        .summary(&oprobe::app::RunRef::from(id.as_str()))
        .unwrap()
        .headline;
    assert!(!app.shows(&en), "English headline in zh: {en}");
    app.press("id:new-run").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    wait_long(&mut app, "text:新建运行");
    app.press("id:dialog-cancel").unwrap();
    choose(&mut app, "English");
    wait_long(&mut app, "text:Where the time went");
}

#[test]
fn the_app_follows_the_system_language() {
    let cx = Ctx::new();
    let mut app = cx.start_in(Locale::parse("zh-CN").unwrap());
    wait_long(&mut app, "text:还没有运行");
    // The empty state's one action says what it does (U7).
    wait_long(&mut app, "text:剖析实验室…");
}

/// Settings says where your own storage goes: an op.toml file and credentials from the
/// environment, with the docs one press away (U7).
#[test]
fn settings_points_to_your_storage() {
    let cx = Ctx::new();
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "text:Profile the lab…");
    app.press_key("ctrl+,").unwrap();
    wait_long(&mut app, "id:settings-dialog");
    wait_long(&mut app, "text:Your storage");
    wait_long(&mut app, "text:/op\\.toml file.*AWS_\\*/");
    assert!(has(&app, "id:settings-storage-docs"));
    app.press("id:dialog-done").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
}

#[test]
fn a_lab_run_streams_into_the_sidebar_and_opens_in_profile() {
    let cx = Ctx::new();
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "text:No runs yet");
    app.press("id:new-run").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    app.clear("id:run-operator").unwrap();
    app.type_text("id:run-operator", "lab://throttle").unwrap();
    app.type_text("id:run-duration", "2s").unwrap();
    // From the Operator page: the new run opens on Profile all the same.
    app.press("id:run-start").unwrap();
    // It streams in: the dialog closes, the running row shows in the sidebar, Stop in the
    // toolbar.
    wait_long(&mut app, "id:live-run");
    assert!(!has(&app, "id:new-run-dialog"));
    // 18.3: nothing says there is no run while the first one is measured, and no number is
    // shown before one is.
    assert!(!app.shows("No runs yet") && !app.shows("No run open"));
    wait_long(&mut app, "text:The run opens here when it ends.");
    assert!(!has(&app, "text:/· 0\\/s ·/"), "{:?}", app.screen().texts());
    app.press_key("ctrl+2").unwrap();
    wait_long(&mut app, "id:stop");
    // It finishes, is saved and opens in Profile.
    wait_long(&mut app, "id:profile");
    wait_long(&mut app, "text:Where the time went");
    // Every chart of the profile: the timeline, the latency distribution, and the throttling
    // finding's evidence (the share throttled per in-flight level).
    wait_long(&mut app, "id:timeline");
    wait_long(&mut app, "id:distribution");
    wait_long(&mut app, "text:Latency distribution");
    wait_long(&mut app, "id:evidence-throttling");
    wait_long(&mut app, "text:Share throttled by requests in flight");
    // The backend's requests by API, the retries, and the counts behind the numbers.
    wait_long(&mut app, "id:requests");
    assert!(app.shows("GetObject"), "{:?}", app.screen().texts());
    wait_long(&mut app, "id:retries");
    wait_long(&mut app, "text:/operations · .* requests/");
    // Details and the run's setup open on demand.
    app.press("id:details").unwrap();
    wait_long(&mut app, "id:details-body");
    wait_long(&mut app, "text:/Bytes asked for/");
    app.press("id:setup").unwrap();
    wait_long(&mut app, "id:setup-body");
    wait_long(&mut app, "text:/^oprobe run lab/");
    let runs = App::new(cx.paths()).list().unwrap().runs;
    assert_eq!(runs.len(), 1);
    wait_long(&mut app, &format!("id:run-{}", runs[0].id));
    wait_long(&mut app, "id:run-again");
}

#[test]
fn operator_toggles_a_layer_and_proves_it_against_the_lab() {
    let cx = Ctx::new();
    // A request cut is sent again after the default retry's wait, about a second: trials no
    // longer than that, of two workers, could finish no operation at all, which judges no pair.
    let id = seed_at(&cx, "lab://stragglers", 16);
    cx.launch(Some(id.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:profile");
    app.press_key("ctrl+2").unwrap();
    wait_long(&mut app, "id:operator");
    app.wait_for("text:No changes yet: switch a layer or change a value above.")
        .unwrap();
    // Switch TailCutLayer into the stack: the change and its diff show.
    app.press("role:switch[layers.tail_cut]").unwrap();
    wait_long(&mut app, "text:layers.tail_cut = on");
    wait_long(&mut app, "text:/TailCutLayer/");
    // Prove it with a short budget: A/B trials stream in, then the verdict and the diff.
    app.clear("id:prove-budget").unwrap();
    app.type_text("id:prove-budget", "3m").unwrap();
    app.press("id:prove-start").unwrap();
    wait_long(&mut app, "text:/of at most/");
    wait_long(&mut app, "id:prove-result");
    // 9.9 O5: A's and B's whole tails, pooled over their trials.
    wait_long(&mut app, "id:prove-tail");
    assert!(
        ["improved", "trade-off", "worse", "inconclusive"]
            .iter()
            .any(|v| app.shows(v)),
        "{:?}",
        app.screen().texts()
    );
    assert!(
        app.shows("The proven diff") || app.shows("The diff that was tested (not proven better)")
    );
    app.wait_for("text:/Pair 1/").unwrap();
    // The pairs are drawn as they converge.
    wait_long(&mut app, "id:prove-chart");
    assert!(app.shows("Change of the objective, pair by pair"));
    // Prove saved its trial runs as children of the prove run: stored, hidden from the list.
    let app_ = App::new(cx.paths());
    let all = app_.list_all().unwrap().runs.len();
    assert!(
        all > app_.list().unwrap().runs.len(),
        "trials are stored and hidden"
    );
}

#[test]
fn proven_change_saves_back_to_op_toml() {
    let cx = Ctx::new();
    let op_file = cx.dir.path().join("op.toml");
    std::fs::write(
        &op_file,
        "url = \"memory://\"\n[options]\nroot = \"/keep\"\n",
    )
    .unwrap();
    let id = cx.seed(op_file.to_str().unwrap());
    cx.launch(Some(id.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:profile");
    app.press_key("ctrl+2").unwrap();
    wait_long(&mut app, "id:operator");
    app.press("role:switch[layers.retry.jitter]").unwrap();
    wait_long(&mut app, "text:layers.retry.jitter = on");
    app.press("id:prove-start").unwrap();
    // 18.3: a target of your own is planned first, as New Run plans it: what the trials send,
    // and nothing sent before Prove is pressed again.
    wait_long(&mut app, "id:prove-plan-dialog");
    wait_long(&mut app, "id:run-plan-ready");
    wait_long(&mut app, "id:plan-proof");
    assert!(!has(&app, "id:stop"), "nothing runs yet");
    app.press("id:prove-confirm").unwrap();
    wait_long(&mut app, "id:prove-result");
    drop(app);
    // Jitter changes nothing on `memory://`: the stored verdict is given instead. 18.2: a
    // change that made things worse is not called proven, and is not offered for saving.
    cx.store_verdict("worse");
    cx.launch(Some(id.clone()));
    let mut app = cx.start();
    // The app opens on the page it was left on.
    wait_long(&mut app, "id:prove-result");
    assert!(app.shows("The diff that was tested (not proven better)"));
    assert!(!app.shows("The proven diff"));
    assert!(!has(&app, "id:save-operator"));
    drop(app);
    cx.store_verdict("improved");
    // The change is saved while the run's rows are still being read.
    let hold = std::sync::Arc::new(AtomicBool::new(true));
    oprobe::ui::set_launch(oprobe::ui::Launch {
        paths: Some(cx.paths()),
        open: Some(id.clone()),
        hold_rows: Some(hold.clone()),
        ..Default::default()
    });
    let mut app = cx.start();
    app.press_key("ctrl+1").unwrap();
    wait_long(&mut app, "id:profile");
    // What the proof was worth is on the first page.
    wait_long(&mut app, "text:/^Proved: .*% .*Save the change/");
    // With the step it asks for beside it.
    assert!(has(&app, "id:case-save"));
    app.press_key("ctrl+2").unwrap();
    wait_long(&mut app, "id:prove-result");
    assert!(app.shows("The proven diff"));
    wait_long(&mut app, "id:save-operator");
    app.press("id:save-operator").unwrap();
    wait_long(&mut app, "text:Saved to op.toml.");
    let saved = std::fs::read_to_string(&op_file).unwrap();
    assert!(saved.contains("jitter = true"), "{saved}");
    assert!(saved.contains("root = \"/keep\""), "{saved}");
    // 10.0 P4: the case is saved (the sidebar says so), and Verify stays on the case after the
    // notice is gone (9.x defect 2: a later notice took the only offer away).
    wait_long(&mut app, &format!("id:case-{id}"));
    app.press("text:Dismiss").unwrap();
    app.press_key("ctrl+1").unwrap();
    wait_long(&mut app, "id:case-verify");
    assert!(app.shows("Case: saved"), "{:?}", app.screen().texts());
    // The rows, once they are there, leave the case as it is by then.
    assert!(has(&app, "id:rows-pending"));
    hold.store(false, Ordering::Relaxed);
    app.wait_for_gone("id:rows-pending", LONG).unwrap();
    assert!(app.shows("Case: saved"), "{:?}", app.screen().texts());
    assert!(has(&app, "id:case-verify"));
    // Verify (9.10): it runs the saved file on the run's workload, planned first as a file's
    // run is; it then opens beside the run it was proved on.
    app.press("id:case-verify").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    let texts = app.screen().texts();
    assert!(
        texts
            .iter()
            // A Windows path is quoted (`'C:\…\op.toml' --preset …`).
            .any(|t| t.starts_with("oprobe run ")
                && t.contains("op.toml")
                && t.contains("--preset small-files")
                && !t.contains("layers.")),
        "{texts:?}"
    );
    app.press("id:run-start").unwrap();
    wait_long(&mut app, "id:compare-table");
}

#[test]
fn the_language_choice_persists() {
    let cx = Ctx::new();
    {
        let mut app = cx.start();
        choose(&mut app, "简体中文");
        wait_long(&mut app, "text:还没有运行");
    }
    {
        let mut app = cx.start();
        wait_long(&mut app, "text:还没有运行");
        // Back to the system's language (English here), remembered too.
        choose(&mut app, "跟随系统");
        wait_long(&mut app, "text:No runs yet");
    }
    let mut app = cx.start();
    wait_long(&mut app, "text:No runs yet");
}

#[test]
fn a_context_menu_compares_and_deletes_runs() {
    let cx = Ctx::new();
    let a = cx.seed("lab://demo");
    let b = cx.seed("lab://throttle");
    let mut app = cx.start();
    choose(&mut app, "English");
    // The newest run is selected; another one joins it from its context menu.
    wait_long(&mut app, &format!("id:run-{b}"));
    app.press(&format!("id:run-{b}")).unwrap();
    app.right_click(&format!("id:run-{a}")).unwrap();
    app.choose_menu_item("Compare With Selected").unwrap();
    wait_long(&mut app, "id:compare-table");
    wait_long(&mut app, "text:2 runs compared");
    assert!(app.shows("Operator vs first"));
    wait_long(&mut app, "id:compare-charts");
    wait_long(&mut app, "id:compare-note");
    assert!(app.shows("Goodput over time") && app.shows("Latency distribution"));
    // The tail of the latency, requests, retries, failures and throttling side by side; p99 and
    // requests over time; each API's requests and TTFB p99.
    for row in [
        "p999",
        "requests_per_s",
        "retries",
        "failed",
        "throttled_count",
    ] {
        wait_long(&mut app, &format!("id:compare-row-{row}"));
    }
    wait_long(&mut app, "id:compare-p99");
    wait_long(&mut app, "id:compare-requests");
    wait_long(&mut app, "id:compare-apis");
    wait_long(&mut app, "id:compare-apis >> text:GetObject");
    // Delete asks first with the system's alert, Cancel its default; Cancel keeps the runs.
    app.answer_dialogs_myself();
    app.right_click(&format!("id:run-{a}")).unwrap();
    app.choose_menu_item("Delete…").unwrap();
    let d = app.pending_dialog().expect("Delete asks first").clone();
    assert_eq!(d.title.as_deref(), Some("Delete 2 runs?"));
    assert_cancel_is_default(&d);
    app.answer_dialog(DialogAnswer::Press("Cancel".into()))
        .unwrap();
    assert_eq!(App::new(cx.paths()).list().unwrap().runs.len(), 2);
    // One run alone, then deleted: it goes to the trash, the other stays and shows.
    app.press(&format!("id:run-{a}")).unwrap();
    app.right_click(&format!("id:run-{a}")).unwrap();
    app.choose_menu_item("Delete…").unwrap();
    let d = app.pending_dialog().expect("Delete asks first").clone();
    assert_eq!(
        d.title.as_deref(),
        Some(format!("Delete run {a}?").as_str())
    );
    app.answer_dialog(DialogAnswer::Press("Delete".into()))
        .unwrap();
    app.wait_for_gone(&format!("id:run-{a}"), LONG).unwrap();
    let left = App::new(cx.paths()).list().unwrap().runs;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, b);
    wait_long(&mut app, "id:profile");
    assert!(
        cx.dir.path().join("data/trash").is_dir(),
        "in oprobe's trash"
    );
    // Undo brings it back.
    wait_long(&mut app, "id:notice-undo");
    app.press("id:notice-undo").unwrap();
    wait_long(&mut app, &format!("id:run-{a}"));
    assert_eq!(App::new(cx.paths()).list().unwrap().runs.len(), 2);
}

/// The alert has a Cancel button (the platform makes it the default) and a destructive one.
fn assert_cancel_is_default(d: &nsh_core::element::AlertDialogRequest) {
    assert!(
        d.buttons
            .iter()
            .any(|b| b.style == DialogButtonStyle::Cancel && b.text == "Cancel"),
        "{d:?}"
    );
    assert!(
        d.buttons
            .iter()
            .any(|b| b.style == DialogButtonStyle::Destructive),
        "{d:?}"
    );
}

#[test]
fn the_menu_shortcuts_drive_the_window() {
    let cx = Ctx::new();
    let id = cx.seed("lab://demo");
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, &format!("id:run-{id}"));
    // New Run (mod+N) and Escape.
    app.press_key("ctrl+n").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    app.press_key("Escape").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
    // Hide and show the sidebar (mod+shift+S).
    app.press_key("ctrl+shift+s").unwrap();
    app.wait_for_gone("id:sidebar", LONG).unwrap();
    wait_long(&mut app, "id:sidebar-show");
    app.press("id:sidebar-show").unwrap();
    wait_long(&mut app, "id:sidebar");
    // Delete (the Delete key off macOS) asks first; not while a field edits.
    app.answer_dialogs_myself();
    app.press_key("Delete").unwrap();
    let d = app.pending_dialog().expect("Delete asks first").clone();
    assert_cancel_is_default(&d);
    app.answer_dialog(DialogAnswer::Press("Cancel".into()))
        .unwrap();
    app.press_key("ctrl+n").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    app.press_key("Delete").unwrap();
    assert!(app.pending_dialog().is_none(), "Delete edits the field");
    app.press_key("Escape").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
}

#[test]
fn the_macos_menu_bar_opens_settings_and_new_run() {
    // On macOS the menus are the system's menu bar, built from the app's items with ⌘
    // shortcuts: a keystroke that does not parse there left the app with the default menu (no
    // Settings, no shortcuts).
    let cx = Ctx::new();
    let mut app = cx.start_on(Os::MacOs, Locale::EN_US);
    wait_long(&mut app, "text:No runs yet");
    // Settings is a window of its own (not modal: no Done), closed by its close button.
    app.press_key("cmd+,").unwrap();
    wait_long(&mut app, "id:settings-dialog");
    assert!(app.window_state("settings").unwrap().is_some());
    assert!(!has(&app, "id:dialog"), "not a dialog over the main window");
    app.press_window_close("settings").unwrap();
    app.wait_for_gone("id:settings-dialog", LONG).unwrap();
    app.press_key("cmd+n").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    app.press_key("Escape").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
    // ⌃⌘S hides the sidebar.
    app.press_key("ctrl+cmd+s").unwrap();
    app.wait_for_gone("id:sidebar", LONG).unwrap();
}

/// The order of two texts on screen (the tree's order: leading to trailing in a row).
fn before(app: &Headless, a: &str, b: &str) -> bool {
    let t = app.screen().texts();
    let (i, j) = (
        t.iter()
            .position(|x| *x == a)
            .unwrap_or_else(|| panic!("{a}: {t:?}")),
        t.iter()
            .position(|x| *x == b)
            .unwrap_or_else(|| panic!("{b}: {t:?}")),
    );
    i < j
}

#[test]
fn the_macos_window_follows_the_mac() {
    let cx = Ctx::new();
    let a = cx.seed("lab://demo");
    let b = cx.seed("lab://demo");
    let mut app = cx.start_on(Os::MacOs, Locale::EN_US);
    wait_long(&mut app, &format!("id:run-{b}"));
    // No primary menu: the menus are the system's menu bar.
    assert!(!has(&app, "id:primary-menu"));
    // Dialog buttons end with the default one.
    app.press_key("cmd+n").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    assert!(before(&app, "Cancel", "Run"), "Cancel, then Run");
    app.press_key("Escape").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
    // ⌘⌫ deletes the selection, asking first; Delete alone does nothing here.
    app.answer_dialogs_myself();
    app.press(&format!("id:run-{a}")).unwrap();
    app.press_key("cmd+Backspace").unwrap();
    let d = app.pending_dialog().expect("⌘⌫ asks first").clone();
    assert_cancel_is_default(&d);
    app.answer_dialog(DialogAnswer::Press("Cancel".into()))
        .unwrap();
    // ⌘-click adds a run to the selection: Compare.
    assert!(
        app.screen()
            .accessibility_state(&format!("id:run-{a}"))
            .unwrap()
            .selected
    );
    app.hold_keys("cmd", true).unwrap();
    app.press(&format!("id:run-{b}")).unwrap();
    app.hold_keys("cmd", false).unwrap();
    wait_long(&mut app, "text:2 runs compared");
    assert_eq!(App::new(cx.paths()).list().unwrap().runs.len(), 2);
}

#[test]
fn the_windows_window_follows_windows() {
    let cx = Ctx::new();
    let id = cx.seed("lab://demo");
    let mut app = cx.start_on(Os::Windows, Locale::EN_US);
    wait_long(&mut app, &format!("id:run-{id}"));
    // Settings is a dialog (Ctrl+,), closed with its close button.
    app.press_key("ctrl+,").unwrap();
    wait_long(&mut app, "id:settings-dialog");
    assert!(has(&app, "text:Settings"));
    app.press("id:dialog-done").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
    // Dialog buttons start with the default one.
    app.press_key("ctrl+n").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    assert!(before(&app, "Run", "Cancel"), "Run, then Cancel");
    // Menu actions wait while a dialog is open: Ctrl+, does not replace New Run.
    app.press_key("ctrl+,").unwrap();
    assert!(has(&app, "id:new-run-dialog"));
    app.press_key("Escape").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
    // The primary menu is flat: About opens the About dialog, Exit is there.
    app.press("id:primary-menu").unwrap();
    let labels: Vec<String> = app
        .menu()
        .expect("the primary menu")
        .iter()
        .map(|e| format!("{e:?}"))
        .collect();
    assert!(labels.iter().any(|l| l.contains("Exit")), "{labels:?}");
    // Help has the glossary of the terms a profile prints (U5).
    assert!(
        labels.iter().any(|l| l.contains("Glossary of Terms")),
        "{labels:?}"
    );
    app.choose_menu_item("About oprobe").unwrap();
    wait_long(&mut app, "id:about-dialog");
    assert!(has(
        &app,
        &format!("text:Version {}", env!("CARGO_PKG_VERSION"))
    ));
    app.press("id:dialog-done").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
    // A run's context menu shows its file in Explorer, in Windows' words.
    app.right_click(&format!("id:run-{id}")).unwrap();
    let labels: Vec<String> = app
        .menu()
        .expect("the context menu")
        .iter()
        .map(|e| format!("{e:?}"))
        .collect();
    assert!(
        labels.iter().any(|l| l.contains("Show in Explorer")),
        "{labels:?}"
    );
    app.choose_menu_item("Copy Run ID").unwrap();
    // Delete asks with Cancel the default.
    app.answer_dialogs_myself();
    app.press(&format!("id:run-{id}")).unwrap();
    app.press_key("Delete").unwrap();
    let d = app.pending_dialog().expect("Delete asks first").clone();
    assert_cancel_is_default(&d);
    app.answer_dialog(DialogAnswer::Press("Cancel".into()))
        .unwrap();
}

#[test]
fn the_sidebar_is_a_keyboard_listbox() {
    let cx = Ctx::new();
    let a = cx.seed("lab://demo");
    let b = cx.seed("lab://demo");
    let c = cx.seed("lab://demo");
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, &format!("id:run-{c}"));
    // One list of options, one stop of Tab.
    assert!(has(&app, "role:listbox"));
    assert_eq!(app.screen().count("role:option").unwrap(), 3);
    let selected = |app: &Headless, id: &str| {
        app.screen()
            .accessibility_state(&format!("id:run-{id}"))
            .unwrap()
            .selected
    };
    // Newest first: c, b, a. A press puts the focus on the list; ↓ moves the selection.
    app.press(&format!("id:run-{c}")).unwrap();
    app.press_key("down").unwrap();
    assert!(selected(&app, &b) && !selected(&app, &c));
    // Shift+↓ extends it: two runs show in Compare.
    app.press_key("shift+down").unwrap();
    wait_long(&mut app, "text:2 runs compared");
    assert!(selected(&app, &a) && selected(&app, &b));
    // Home goes to the first run alone; End to the last.
    app.press_key("home").unwrap();
    assert!(selected(&app, &c) && !selected(&app, &a));
    app.press_key("end").unwrap();
    assert!(selected(&app, &a) && !selected(&app, &c));
    // Type-select: the run whose short id starts with what is typed.
    let short = b.rsplit('-').next().unwrap().to_owned();
    for ch in short.chars().take(4) {
        app.press_key(&ch.to_string()).unwrap();
    }
    assert!(selected(&app, &b), "typed {short}");
    // Delete asks first.
    app.answer_dialogs_myself();
    app.press_key("Delete").unwrap();
    let d = app.pending_dialog().expect("Delete asks first").clone();
    assert_eq!(
        d.title.as_deref(),
        Some(format!("Delete run {b}?").as_str())
    );
    app.answer_dialog(DialogAnswer::Press("Cancel".into()))
        .unwrap();
    // The width and the sidebar's visibility are remembered.
    app.press_key("ctrl+shift+s").unwrap();
    app.wait_for_gone("id:sidebar", LONG).unwrap();
    drop(app);
    let mut app = cx.start_without_sidebar();
    wait_long(&mut app, "id:sidebar-show");
}

/// 9.x defects 4 and 5: a run the CLI made while the app is open appears in the sidebar, and
/// Compare orders runs by time whatever the order they were selected in (newest first made a
/// fix look like +3864 %).
#[test]
fn cli_runs_appear_and_compare_orders_by_time() {
    let cx = Ctx::new();
    let a = cx.seed("lab://demo");
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, &format!("id:run-{a}"));
    // Made by another process (the CLI) while the app is open, in a later second: a start is
    // stamped to the second, and runs of one second are ordered by their ids' random tags.
    next_second(&a);
    let b = cx.seed("lab://demo");
    wait_long(&mut app, &format!("id:run-{b}"));
    // Newest first in the sidebar: select b, then extend to a.
    app.press(&format!("id:run-{b}")).unwrap();
    app.press_key("shift+down").unwrap();
    wait_long(&mut app, "text:2 runs compared");
    wait_long(&mut app, &format!("id:compare-col0-{a}"));
    wait_long(&mut app, &format!("id:compare-col1-{b}"));
}

/// A bucket's address dragged out of a browser (nsh 0.9 hands a drop's web links to the app)
/// opens New Run on it: the cloud address is the bucket's URL, as when it is pasted.
#[test]
fn a_bucket_link_dropped_on_the_window_opens_new_run_on_it() {
    let cx = Ctx::new();
    let mut app = cx.start();
    app.drop_files(
        "id:sidebar",
        vec!["https://bkt.s3.amazonaws.com/data".into()],
    )
    .unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    wait_long(&mut app, "text:s3://bkt/data");
}

/// A link copied from a cloud console names its bucket too.
#[test]
fn a_console_link_dropped_on_the_window_opens_new_run_on_its_bucket() {
    let cx = Ctx::new();
    let mut app = cx.start();
    app.drop_files(
        "id:sidebar",
        vec!["https://console.cloud.google.com/storage/browser/bkt/tables?project=p1".into()],
    )
    .unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    wait_long(&mut app, "text:gs://bkt/tables");
}

/// A link that names no storage opens nothing.
#[test]
fn a_web_link_that_is_no_storage_is_ignored() {
    let cx = Ctx::new();
    let mut app = cx.start();
    app.drop_files("id:sidebar", vec!["https://example.com/page".into()])
        .unwrap();
    app.wait_for_within("id:new-run-dialog", std::time::Duration::from_millis(500))
        .unwrap_err();
}

/// A run the CLI stores before the app's first look at the store still shows. 10.0 took the
/// store's first fingerprint on the first one-second tick, after the run list was read: a run
/// stored in between was in the fingerprint and never listed.
#[test]
fn a_run_stored_before_the_first_look_at_the_store_shows() {
    let cx = Ctx::new();
    let a = cx.seed("lab://demo");
    let mut app = cx.start();
    let b = cx.seed("lab://demo");
    wait_long(&mut app, &format!("id:run-{a}"));
    wait_long(&mut app, &format!("id:run-{b}"));
}

/// T6. The menu bar is rebuilt only when something it shows changes. 9.2 rebuilt it whenever
/// the selection changed, and nsh gives the items of a rebuilt bar new ids: a shortcut typed
/// right after an arrow key in the sidebar named an item that was gone and did nothing.
#[test]
fn a_shortcut_typed_ahead_of_a_selection_change_is_not_lost() {
    let cx = Ctx::new();
    let a = cx.seed("lab://demo");
    let b = cx.seed("lab://demo");
    let mut app = cx.start();
    let selected = |app: &Headless, id: &str| {
        app.screen()
            .accessibility_state(&format!("id:run-{id}"))
            .unwrap()
            .selected
    };
    // Newest first: b, a. A press puts the focus on the list.
    app.press(&format!("id:run-{b}")).unwrap();
    // ↓ and Ctrl+2 typed ahead: the app has not handled the arrow (the selection moving to
    // `a`, which then loads) when the shortcut comes.
    app.press_keys(&["down", "ctrl+2"]).unwrap();
    wait_long(&mut app, "id:operator");
    assert!(selected(&app, &a) && !selected(&app, &b));
    // And back, across the load of the other run.
    app.press_keys(&["up", "ctrl+1"]).unwrap();
    wait_long(&mut app, "id:profile");
    assert!(selected(&app, &b) && !selected(&app, &a));
    // A change of what the bar shows still rebuilds it (nsh 0.7 has no stable item ids): one
    // run selected becoming several enables Compare, so only a shortcut typed after the app
    // has handled that arrow is sure to arrive.
    app.press_key("shift+down").unwrap();
    wait_long(&mut app, "text:2 runs compared");
    app.press_keys(&["ctrl+shift+s"]).unwrap();
    app.wait_for_gone("id:sidebar", LONG).unwrap();
}

#[test]
fn new_run_plans_a_real_target_first() {
    let cx = Ctx::new();
    let mut app = cx.start();
    choose(&mut app, "English");
    app.press("id:new-run").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    // A lab run starts at once; a real target plans first.
    assert!(has(&app, "text:Run"));
    app.clear("id:run-operator").unwrap();
    app.type_text("id:run-operator", "memory://").unwrap();
    wait_long(&mut app, "text:Review Plan");
    app.press("id:run-start").unwrap();
    wait_long(&mut app, "id:run-plan-ready");
    wait_long(&mut app, "text:/^Writes .* objects under/");
    wait_long(&mut app, "text:Run");
    // A change of the form drops the plan.
    app.type_text("id:run-duration", "3s").unwrap();
    wait_long(&mut app, "text:Review Plan");
    app.press_key("Escape").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
}

#[test]
fn quitting_during_a_run_asks_first() {
    let cx = Ctx::new();
    let mut app = cx.start();
    choose(&mut app, "English");
    app.press("id:new-run").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    app.clear("id:run-operator").unwrap();
    app.type_text("id:run-operator", "lab://demo").unwrap();
    app.type_text("id:run-duration", "60s").unwrap();
    app.press("id:run-start").unwrap();
    wait_long(&mut app, "id:stop");
    app.answer_dialogs_myself();
    // Ctrl+Q (GNOME's Quit) asks; Cancel keeps it running.
    app.press_key("ctrl+q").unwrap();
    let d = app.pending_dialog().expect("Quit asks first").clone();
    assert_eq!(
        d.title.as_deref(),
        Some("A run is in progress. Stop it and quit?")
    );
    assert!(d.buttons.iter().any(|b| b.text == "Stop and Quit"));
    assert_cancel_is_default(&d);
    app.answer_dialog(DialogAnswer::Press("Cancel".into()))
        .unwrap();
    assert!(has(&app, "id:stop"));
    // The window's close button asks too and leaves the window open.
    app.press_window_close("main").unwrap();
    assert!(app.pending_dialog().is_some(), "closing asks first");
    app.answer_dialog(DialogAnswer::Press("Cancel".into()))
        .unwrap();
    assert!(app.window_state("main").unwrap().is_some_and(|w| w.visible));
    assert!(has(&app, "id:stop"));
    app.press("id:stop").unwrap();
    app.wait_for_gone("id:stop", LONG).unwrap();
}

/// Start a run of `lab://demo` long enough to quit during it, and ask to quit: the alert.
fn quit_during_a_run(app: &mut Headless) {
    choose(app, "English");
    app.press("id:new-run").unwrap();
    wait_long(app, "id:new-run-dialog");
    app.clear("id:run-operator").unwrap();
    app.type_text("id:run-operator", "lab://demo").unwrap();
    app.type_text("id:run-duration", "60s").unwrap();
    app.press("id:run-start").unwrap();
    wait_long(app, "id:stop");
    app.answer_dialogs_myself();
    app.press_key("ctrl+q").unwrap();
    assert!(app.pending_dialog().is_some(), "Quit asks first");
}

/// K1-10. "Stop and Quit" stops the run and quits once it has removed its test data: the
/// Quitting dialog shows the wait, and the app quits by itself. (9.2 quit at once and then
/// blocked the app's thread, the window frozen, for up to 30 s.)
#[test]
fn stop_and_quit_waits_for_the_cleanup_and_then_quits() {
    let cx = Ctx::new();
    let mut app = cx.start();
    quit_during_a_run(&mut app);
    app.answer_dialog(DialogAnswer::Press("Stop and Quit".into()))
        .unwrap();
    // Not gone yet, or gone already: never quit with the job still running.
    let waiting = !app.quit();
    if waiting {
        assert!(has(&app, "id:quit-dialog"), "the wait is shown");
        assert!(!has(&app, "id:quit-anyway"), "it has not given up");
        // The wait is not cancelled: its job is stopped already.
        app.press_key("Escape").unwrap();
        assert!(app.quit() || has(&app, "id:quit-dialog"));
    }
    let deadline = std::time::Instant::now() + LONG;
    while !app.quit() {
        assert!(std::time::Instant::now() < deadline, "the app did not quit");
        app.wait(Duration::from_millis(50)).unwrap();
    }
    // Its job is over (a run stopped before it measured anything saves nothing; one stopped
    // later is saved as a partial run).
    assert!(!oprobe::ui::jobs::busy());
    let runs = App::new(cx.paths()).list().unwrap().runs;
    assert!(runs.iter().all(|r| r.partial.is_some()), "{runs:?}");
}

/// K1-10. When the wait gives up (here at once: `Launch::stop_grace`), the dialog says what
/// was left and where, and quits only when asked. (9.2 printed one line to a stderr a
/// desktop app does not have, and quit.)
#[test]
fn quitting_says_what_was_left_when_it_gives_up() {
    let cx = Ctx::new();
    let mut app = cx.start_giving_up_at_once();
    quit_during_a_run(&mut app);
    app.answer_dialog(DialogAnswer::Press("Stop and Quit".into()))
        .unwrap();
    wait_long(&mut app, "id:quit-anyway");
    assert!(app.shows("The cleanup did not finish"));
    wait_long(
        &mut app,
        "text:/^The run of lab:\\/\\/demo (had not stopped|was still removing its test data)\\.$/",
    );
    wait_long(
        &mut app,
        "text:/oprobe-run-…\\/ prefix may be left on the target/",
    );
    app.press("id:quit-anyway").unwrap();
    assert!(app.quit());
    // Given up on: quitting no longer waits for it.
    assert!(!oprobe::ui::jobs::busy());
}

/// A run long enough to brush: three seconds of a lab scenario (several verbs).
fn seed_long(cx: &Ctx, operator: &str) -> String {
    seed_at(cx, operator, 32)
}

/// A throttled run whose requests per second have a chart of their own: they do when an interval
/// holds over 2 % more requests than operations (`TimelineView::layout`). At 32 workers the
/// retries are 2.1 % of a second, and a slower runner had no chart; at 64 they are 5 %.
fn seed_retried(cx: &Ctx) -> String {
    seed_at(cx, "lab://throttle", 64)
}

fn seed_at(cx: &Ctx, operator: &str, workers: usize) -> String {
    let app = App::new(cx.paths());
    let req = RunRequest {
        operators: vec![operator.to_owned()],
        workload: WorkloadInput {
            duration: Some("3s".into()),
            // Past the throttling lab's limit, so it throttles.
            concurrency: Some(workers),
            ..small()
        },
        ..Default::default()
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    match rt
        .block_on(app.run(req, EventSink::silent(), Cancel::new()))
        .unwrap()
    {
        RunOutcome::Run(set) => set.runs[0].run_id.clone(),
        RunOutcome::Plan(_) => unreachable!(),
    }
}

fn right(by: f32) -> nsh_core::Point<Points> {
    nsh_core::geometry::point(Points(by), Points(0.0))
}

#[test]
fn a_drag_selects_a_range_and_the_profile_recomputes_it() {
    let cx = Ctx::new();
    let id = seed_retried(&cx);
    cx.launch(Some(id.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:chart-goodput");
    wait_long(&mut app, "id:range-hint");
    // Every chart says what it shows to a screen reader.
    wait_long(&mut app, "label:/^Goodput over /");
    wait_long(&mut app, "label:/^Requests per second over /");
    wait_long(&mut app, "label:/operations per cell$/");
    // A drag across the goodput chart selects a range: the numbers are the range's.
    app.drag("id:chart-goodput", right(160.0), DragOptions::default())
        .unwrap();
    wait_long(&mut app, "id:range-bar");
    wait_long(&mut app, "text:/^Selected /");
    wait_long(
        &mut app,
        "text:/operations · .* requests in the .* selected/",
    );
    // Clear drops it.
    app.press("id:range-clear").unwrap();
    app.wait_for_gone("id:range-bar", LONG).unwrap();
    wait_long(&mut app, "text:/operations · .* requests · .* measured/");
    // A drag across the heatmap selects one too, and Escape drops it.
    app.drag("id:heatmap", right(-120.0), DragOptions::default())
        .unwrap();
    wait_long(&mut app, "id:range-bar");
    app.press_key("Escape").unwrap();
    app.wait_for_gone("id:range-bar", LONG).unwrap();
}

#[test]
fn findings_apis_and_the_verb_filter_drill_down() {
    let cx = Ctx::new();
    let id = seed_retried(&cx);
    cx.launch(Some(id.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    // The throttling lab is a request-rate limit: `rate_limit` when its ceiling fits with
    // confidence, `throttling` otherwise (how close the run came to it under load).
    let code = ["throttling", "rate_limit"][wait_any(
        &mut app,
        &["id:finding-throttling", "id:finding-rate_limit"],
    )];
    // A finding's examples open on demand, request by request.
    assert!(!app.shows("id:examples"));
    wait_long(&mut app, "text:/^Show \\d+ examples$/");
    app.press(&format!("id:examples-{code}")).unwrap();
    wait_long(&mut app, "id:examples");
    wait_long(&mut app, "text:Hide examples");
    // Every row it was made from, in the evidence table: the refused requests alone.
    app.press(&format!("id:rows-{code}")).unwrap();
    wait_long(&mut app, "id:finding-rows-table >> role:cell");
    only_refused(&app, "id:finding-rows-table");
    app.press(&format!("id:rows-{code}")).unwrap();
    app.wait_for_gone("id:finding-rows", LONG).unwrap();
    // An API lists its requests; one of them opens its operation's waterfall.
    app.press("id:api-row-0").unwrap();
    wait_long(&mut app, "id:api-drill");
    wait_long(&mut app, "text:/^\\w+ requests$/");
    wait_long(&mut app, "id:api-drill-table >> role:cell");
    app.press("id:api-drill-table >> role:cell >> nth=0")
        .unwrap();
    wait_long(&mut app, "id:evidence-waterfall");
    // The timeline follows the verb filter; what it does not split by verb says so.
    wait_long(&mut app, "id:verb-filter");
    app.press("id:verb-filter >> text:stat").unwrap();
    wait_long(&mut app, "text:Goodput · stat");
    wait_long(&mut app, "text:Requests per second · all verbs");
    // Throughput over time: its own chart, or goodput's right axis when every operation moves
    // the same bytes (`TimelineView::layout`) — then a verb's goodput is not every
    // operation's, and it has its chart again.
    wait_long(&mut app, "id:chart-throughput");
    app.press("id:verb-filter >> text:All verbs").unwrap();
    app.wait_for_gone("text:Goodput · stat", LONG).unwrap();
    // The throttled responses (and the retries) on their own axis.
    wait_long(&mut app, "id:chart-problems");
    wait_long(&mut app, "label:/^Problems per second over /");
    wait_long(&mut app, "id:timeline >> text:throttled responses");
    // The latency distribution is a tail plot with p99.9 marked.
    wait_long(
        &mut app,
        "id:distribution >> text:/^Share of operations slower than a latency/",
    );
    // A click on a heatmap cell (a press that barely moves) lists the operations behind it.
    app.drag("id:heatmap", right(1.0), DragOptions::default())
        .unwrap();
    wait_long(&mut app, "id:cell-drill");
    wait_long(&mut app, "text:/^Operations at /");
    rows_listed(&mut app, "cell-drill", None);
}

/// Every request row the table `sel` shows was refused.
fn only_refused(app: &Headless, sel: &str) {
    let rows = app
        .screen()
        .match_texts(&format!("{sel} >> role:row"))
        .unwrap();
    // The first row is the titles'.
    let refused = rows.iter().filter(|r| r.contains("503 ")).count();
    assert!(refused > 0 && refused + 1 == rows.len(), "{rows:?}");
}

/// How many rows the evidence table `id` says it lists (once it lists other than `not`).
fn rows_listed(app: &mut Headless, id: &str, not: Option<u64>) -> u64 {
    let until = std::time::Instant::now() + LONG;
    loop {
        let said = app
            .screen()
            .match_texts(&format!("id:{id}-count"))
            .unwrap()
            .concat();
        let n: String = said
            .split(" rows")
            .next()
            .unwrap()
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect();
        if let Ok(n) = n.parse()
            && Some(n) != not
        {
            return n;
        }
        assert!(std::time::Instant::now() < until, "{id} says {said:?}");
        app.idle(Duration::from_millis(50)).unwrap();
    }
}

/// 16.0: every operation and request of the run, however many: only the rows in view are made,
/// and they sort, narrow, follow the range selected and open request by request.
#[test]
fn the_evidence_table_lists_sorts_and_narrows_every_row() {
    let cx = Ctx::new();
    let id = seed_retried(&cx);
    let run = *App::new(cx.paths())
        .show(oprobe::app::RunRef::from(id.as_str()))
        .unwrap()
        .full
        .unwrap();
    cx.launch(Some(id));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:evidence-open");
    assert!(!has(&app, "id:evidence-table"));
    app.press("id:evidence-open").unwrap();
    wait_long(&mut app, "id:evidence-table >> role:cell");
    let all = rows_listed(&mut app, "evidence", None);
    assert_eq!(all, run.ops.len() as u64);
    assert!(all > 200, "{all} operations: too few to scroll");
    let rows = app.screen().count("id:evidence-table >> role:row").unwrap();
    assert!((4..120).contains(&rows), "{rows} rows made of {all}");
    // Refused, then the requests they were.
    app.press("id:evidence >> text:Throttled").unwrap();
    let refused = rows_listed(&mut app, "evidence", Some(all));
    assert_eq!(
        refused,
        run.ops.iter().filter(|o| o.throttled).count() as u64
    );
    app.press("id:evidence >> text:Requests").unwrap();
    let requests = rows_listed(&mut app, "evidence", Some(refused));
    assert_eq!(
        requests,
        run.reqs.iter().filter(|q| q.is_throttle()).count() as u64
    );
    only_refused(&app, "id:evidence-table");
    app.press("id:evidence >> text:All").unwrap();
    let sent = rows_listed(&mut app, "evidence", Some(requests));
    // A key no operation has.
    app.type_text("id:evidence-key", "no such key").unwrap();
    assert_eq!(rows_listed(&mut app, "evidence", Some(sent)), 0);
    wait_long(&mut app, "text:No row matches.");
    for _ in 0.."no such key".len() {
        app.press_key("backspace").unwrap();
    }
    assert_eq!(rows_listed(&mut app, "evidence", Some(0)), sent);
    // A range selected on a chart narrows them too.
    app.drag("id:chart-goodput", right(160.0), DragOptions::default())
        .unwrap();
    assert!(rows_listed(&mut app, "evidence", Some(sent)) < sent);
    app.press("id:evidence-table >> role:cell >> nth=0")
        .unwrap();
    wait_long(&mut app, "id:evidence >> id:evidence-waterfall");
}

/// 16.0: mod+K finds a finding, a command or a run, and goes there.
#[test]
fn find_goes_to_a_finding_a_command_and_a_run() {
    let cx = Ctx::new();
    let other = cx.seed("memory://");
    next_second(&other);
    let id = seed_retried(&cx);
    let mut app = cx.start();
    choose(&mut app, "English");
    let code = ["throttling", "rate_limit"][wait_any(
        &mut app,
        &["id:finding-throttling", "id:finding-rate_limit"],
    )];
    let find = |app: &mut Headless, what: &str| {
        app.press_key("mod+k").unwrap();
        wait_long(app, "id:find");
        app.idle(Duration::from_millis(100)).unwrap();
        app.type_text("id:find", what).unwrap();
        app.idle(Duration::from_millis(100)).unwrap();
        app.press_key("enter").unwrap();
        app.wait_for_gone("id:find", LONG).unwrap();
    };
    // From Operator, a finding brings back the Profile.
    find(&mut app, "operator");
    app.wait_for_gone("id:profile", LONG).unwrap();
    find(&mut app, code);
    wait_long(&mut app, &format!("id:finding-{code}"));
    find(&mut app, &other);
    app.wait_for_gone(&format!("id:finding-{code}"), LONG)
        .unwrap();
    find(&mut app, &id);
    wait_long(&mut app, &format!("id:finding-{code}"));
    // Escape closes it; nothing found says so.
    app.press_key("mod+k").unwrap();
    wait_long(&mut app, "id:find");
    app.type_text("id:find", "zzzz").unwrap();
    wait_long(&mut app, "text:Nothing matches.");
    app.press_key("escape").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:find", LONG).unwrap();
}

/// 16.0: a term says what it means where it stands, in the app's language.
#[test]
fn a_term_says_what_it_means_where_it_stands() {
    let cx = Ctx::new();
    cx.seed("memory://");
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:term-metric.goodput");
    // The page is built again when its rows land, and the test's pointer rests on what it left.
    app.wait_for_gone("id:rows-pending", LONG).unwrap();
    assert!(!has(&app, "id:term-card"));
    app.hover("id:term-metric.goodput").unwrap();
    wait_long(&mut app, "text:/^Successful operations per second/");
    app.hover("id:sidebar").unwrap();
    app.wait_for_gone("id:term-card", LONG).unwrap();
}

#[test]
fn the_profile_shows_every_captured_signal_where_it_explains_something() {
    let cx = Ctx::new();
    let id = seed_long(&cx, "lab://stragglers");
    // The slowest operation as it reads when its async call stack was captured in flight.
    let shown = App::new(cx.paths())
        .show(oprobe::app::RunRef::from(id.as_str()))
        .unwrap();
    let mut run = *shown.full.unwrap();
    let slowest = run.report.slowest[0];
    run.ops
        .iter_mut()
        .find(|o| o.op_id == slowest)
        .unwrap()
        .await_tree = Some("read.full [400ms]\n  GetObject [400ms]".into());
    oprobe::store::runs::write_run_file(std::path::Path::new(&shown.path), &run).unwrap();
    cx.launch(Some(id.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:chart-inflight");
    // In flight with the connections dialed per interval (the client's CPU has its own chart,
    // drawn when the client was saturated).
    wait_long(&mut app, "id:timeline >> text:new connections");
    // The same statistics as `oprobe show` in the API table.
    wait_long(&mut app, "id:requests >> text:Total p50 / p99");
    // Each verb with its rates.
    wait_long(&mut app, "id:verbs >> text:/MiB\\/s · .* req\\/op$/");
    // The consumer's stall is its own segment of the waterfall.
    wait_long(&mut app, "id:slowest >> text:stall");
    // Connections: one model with the CLI's, the kernel's view where the kernel gives it; the
    // dials counted once, with their window.
    wait_long(&mut app, "id:connections");
    wait_long(&mut app, "id:conn-dialed >> text:/in the window$/");
    assert!(!app.shows("HTTP/2 0"), "no protocol that carried nothing");
    #[cfg(target_os = "linux")]
    {
        wait_long(&mut app, "id:conn-tcp");
        wait_long(&mut app, "id:conn-min-rtt");
    }
    // A finding's evidence is labelled, its values in the tiles' format.
    wait_long(
        &mut app,
        "id:finding-tail_stragglers >> text:Typical time to first byte",
    );
    wait_long(&mut app, "id:finding-tail_stragglers >> text:APIs affected");
    wait_long(&mut app, "id:finding-tail_stragglers >> text:/^\\d.* ms$/");
    // 14.0: the stages over the run on the shared axis, each latency band's stages, the waste
    // and the headroom, the connections as lanes, and what larger requests buy on demand.
    wait_long(&mut app, "id:chart-stages");
    wait_long(&mut app, "id:latency-anatomy >> text:/^p99/");
    wait_long(
        &mut app,
        "id:insight-lines >> text:/of requests and .* of bytes wasted/",
    );
    wait_long(&mut app, "id:chart-lanes");
    assert!(!has(&app, "id:size-curve"));
    app.press("id:load").unwrap();
    wait_long(&mut app, "id:size-curve >> text:/waits .* · transfers/");
    // Details: the bytes on the wire, from the kernel's counters.
    app.press("id:details").unwrap();
    wait_long(&mut app, "id:details-body");
    #[cfg(target_os = "linux")]
    wait_long(&mut app, "id:bytes-wire");
    wait_long(&mut app, "id:details-body >> text:/ – /");
    // A slow operation's async call stack opens under its waterfall on demand (every slow
    // operation of a live run has one; the slowest is first).
    let toggle = "id:slowest >> id:await-tree-toggle >> nth=0";
    wait_long(&mut app, toggle);
    assert!(!has(&app, "id:await-tree-body"));
    app.press(toggle).unwrap();
    wait_long(&mut app, "id:await-tree-body");
}

/// 14.0: with nothing chosen, Prove tries every remedy and proves the whole operator; the result
/// explains each step and where the time moved, and the layers say what they did in the run.
#[test]
fn prove_without_a_choice_proves_the_whole_operator_step_by_step() {
    let cx = Ctx::new();
    let id = seed_long(&cx, "lab://stragglers");
    cx.launch(Some(id));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:profile");
    app.press_key("ctrl+2").unwrap();
    wait_long(&mut app, "id:operator");
    wait_long(&mut app, "id:effect-retry");
    wait_long(&mut app, "text:/retried nothing/");
    // Nothing chosen is the whole operator.
    wait_long(&mut app, "id:prove-objective-per-step");
    app.press("id:prove-start").unwrap();
    wait_long(&mut app, "text:/^Step 1: /");
    wait_long(&mut app, "id:prove-result");
    wait_long(&mut app, "id:prove-step-0");
    wait_long(&mut app, "id:prove-stages");
}

#[test]
fn concurrent_limit_toggle_seeds_default_and_stored_proves_reload_and_compare_trials() {
    let cx = Ctx::new();
    let id_a = cx.seed("lab://clean");
    let id_b = cx.seed("lab://throttle");
    // Run a short prove on id_a via the service layer so `<prove_id>.prove.json` and trial runs exist.
    {
        let svc = App::new(cx.paths());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let req = oprobe::app::ProveRequest {
            run: id_a.clone(),
            with: vec!["layers.retry.jitter=on".into()],
            trial_duration: Some("300ms".into()),
            // Three pairs, whatever the machine: a budget of 1 s ran out before one pair on a
            // slow Windows runner, and the prove had no A/B trials to show or compare.
            pairs: 3,
            budget: Some("2m".into()),
            ..Default::default()
        };
        let _ = rt
            .block_on(svc.prove(req, EventSink::silent(), Cancel::new()))
            .unwrap();
    }
    cx.launch(Some(id_a.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:profile");
    app.press_key("ctrl+2").unwrap();
    wait_long(&mut app, "id:operator");
    // Stored prove is loaded automatically for id_a!
    wait_long(&mut app, "id:prove-result");
    wait_long(&mut app, "id:compare-prove-trials");
    // Toggling `layers.concurrent_limit` seeds `http = 32` instead of snapping back off.
    app.press("role:switch[layers.concurrent_limit]").unwrap();
    wait_long(&mut app, "text:layers.concurrent_limit.http = 32");
    // Switching to id_b hides id_a's prove; switching back restores id_a's stored prove.
    app.press(&format!("id:run-{id_b}")).unwrap();
    app.wait_for_gone("id:prove-result", LONG).unwrap();
    app.press(&format!("id:run-{id_a}")).unwrap();
    wait_long(&mut app, "id:prove-result");
    // Comparing the stored prove's A/B trials opens Compare on those trial runs.
    app.press("id:compare-prove-trials").unwrap();
    wait_long(&mut app, "id:compare-table");
    wait_long(&mut app, "text:2 runs compared");
}

/// 18.2: a prove keeps its progress and its Stop while another run is shown, and no second one
/// starts beside it. 18.1 took it for ended.
#[test]
fn a_prove_goes_on_while_another_run_is_shown() {
    let cx = Ctx::new();
    let id_a = cx.seed("lab://clean");
    let id_b = cx.seed("memory://");
    cx.launch(Some(id_a.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:profile");
    app.press_key("ctrl+2").unwrap();
    wait_long(&mut app, "id:operator");
    app.press("role:switch[layers.retry.jitter]").unwrap();
    app.press("id:prove-start").unwrap();
    wait_long(&mut app, "id:prove-progress");
    app.press(&format!("id:run-{id_b}")).unwrap();
    app.wait_for_gone("id:prove-progress", LONG).unwrap();
    wait_long(&mut app, "id:stop");
    assert!(app.shows("Stop"), "{:?}", app.screen().texts());
    app.press("id:stop").unwrap();
    app.wait_for_gone("id:stop", LONG).unwrap();
}

/// 18.2: the page of a run that cannot be read, or that another process deleted, is not left
/// showing: 18.1 kept the run shown before, with its buttons.
#[test]
fn a_run_that_is_gone_or_unreadable_leaves_no_page() {
    let cx = Ctx::new();
    let a = cx.seed("memory://");
    next_second(&a);
    let b = cx.seed("memory://");
    let file = |id: &str| {
        cx.paths()
            .data_dir
            .join("runs")
            .join(format!("{id}.oprobe"))
    };
    cx.launch(Some(b.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:profile");
    std::fs::write(file(&a), b"not a run").unwrap();
    app.press(&format!("id:run-{a}")).unwrap();
    app.wait_for_gone("id:profile", LONG).unwrap();
    wait_long(&mut app, "id:notice");
    app.press(&format!("id:run-{b}")).unwrap();
    wait_long(&mut app, "id:profile");
    App::new(cx.paths()).rm(&[b.as_str().into()]).unwrap();
    app.wait_for_gone("id:profile", LONG).unwrap();
    assert!(app.shows(&format!("{b} was deleted outside the app.")));
}

#[test]
fn standalone_prove_json_opens_without_origin_run_and_fields_clear_without_snapback() {
    let cx = Ctx::new();
    let id = cx.seed("lab://clean");
    let prove_file = {
        let svc = App::new(cx.paths());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let req = oprobe::app::ProveRequest {
            run: id.clone(),
            with: vec!["layers.retry.jitter=on".into()],
            trial_duration: Some("300ms".into()),
            // Three pairs, whatever the machine: a budget of 1 s ran out before one pair on a
            // slow Windows runner, and the prove had no A/B trials to show or compare.
            pairs: 3,
            budget: Some("2m".into()),
            ..Default::default()
        };
        let out = match rt
            .block_on(svc.prove(req, EventSink::silent(), Cancel::new()))
            .unwrap()
        {
            oprobe::app::ProveOutcome::Proved(p) => *p,
            oprobe::app::ProveOutcome::Plan(_) => unreachable!(),
        };
        // A sized prove: its sweep is plotted with the knee marked.
        let mut out = out;
        let mut trial = out.trials[0].clone();
        trial.kind = oprobe::app::prove::TrialKind::Sizing;
        trial.pair = None;
        for (v, feasible) in [("1", true), ("3", true), ("5", false)] {
            let mut t = trial.clone();
            t.value = Some(v.into());
            t.feasible = feasible;
            out.trials.insert(0, t);
        }
        out.sizing = Some(oprobe::app::prove::Sizing {
            path: "layers.retry.max_times".into(),
            value: "3".into(),
            start: "1".into(),
            feasible: true,
            unmeasured: None,
        });
        let external = cx.dir.path().join("shared.prove.json");
        std::fs::write(&external, serde_json::to_vec_pretty(&out).unwrap()).unwrap();
        // Delete both the origin run and the stored prove so `shared.prove.json` is truly standalone.
        svc.rm(&[
            oprobe::app::RunRef::from(out.prove_id.as_str()),
            oprobe::app::RunRef::from(id.as_str()),
        ])
        .unwrap();
        external
    };
    // The prove file is read off the UI thread (11.1 U1: parsed twice, and every trial's
    // whole run file read, on the UI thread): while reads are held, the app answers and the
    // prove waits.
    let hold = std::sync::Arc::new(AtomicBool::new(true));
    oprobe::ui::set_launch(oprobe::ui::Launch {
        paths: Some(cx.paths()),
        open: Some(prove_file.to_string_lossy().into_owned()),
        hold_reads: Some(hold.clone()),
        ..Default::default()
    });
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:loading");
    assert!(!has(&app, "id:prove-result"), "read on the UI thread");
    hold.store(false, Ordering::Relaxed);
    wait_long(&mut app, "id:operator");
    wait_long(&mut app, "id:prove-result");
    wait_long(&mut app, "text:/Pair 1/");
    wait_long(&mut app, "id:prove-sizing");
    wait_long(&mut app, "text:Sizing sweep · layers.retry.max_times");
    wait_long(&mut app, "id:prove-notes");
    // Typing into a parameter field and clearing it never snaps back to the base value.
    app.type_text("id:layers.retry.max_times", "7").unwrap();
    wait_long(&mut app, "text:layers.retry.max_times = 7");
    app.clear("id:layers.retry.max_times").unwrap();
    app.wait_for_gone("text:layers.retry.max_times = 7", LONG)
        .unwrap();
}

/// nsh's window model: the app root is an invisible host, so an app that declared no
/// window of its own would show nothing on a desktop. The app opens its one window, `main`,
/// with its content in it; on macOS Settings is a window of its own beside it.
#[test]
fn the_app_opens_its_main_window_with_its_content() {
    let cx = Ctx::new();
    let mut app = cx.start();
    assert_eq!(app.window_ids().unwrap(), vec!["main".to_owned()]);
    let state = app.window_state("main").unwrap().expect("main is open");
    assert!(state.visible, "{state:?}");
    let sidebar = app.screen().layout("id:sidebar").unwrap().expect("drawn");
    assert!(sidebar.bounds.size.width.0 > 0.0 && sidebar.bounds.size.height.0 > 0.0);
    drop(app);
    let mut app = cx.start_on(Os::MacOs, Locale::EN_US);
    app.press_key("cmd+,").unwrap();
    wait_long(&mut app, "id:settings-dialog");
    assert_eq!(
        app.window_ids().unwrap(),
        vec!["main".to_owned(), "settings".to_owned()]
    );
    // Closing the main window quits (one window: macOS too).
    app.press_window_close("settings").unwrap();
    app.wait_for_gone("id:settings-dialog", LONG).unwrap();
    app.press_window_close("main").unwrap();
    assert!(app.quit(), "closing the last window quits");
}

impl Ctx {
    /// The app on a terminal grid 200 columns wide and 40 rows high.
    fn start_in_terminal(&self) -> Headless {
        self.start_in_terminal_of(200, 40)
    }

    /// The app on a terminal of `cols` × `rows`.
    fn start_in_terminal_of(&self, cols: u16, rows: u16) -> Headless {
        let viewport = Size::new(
            Points(f32::from(cols) * 8.0),
            Points(f32::from(rows) * 16.0),
        );
        let config = EngineConfig {
            viewport,
            data_dir: Some(self.dir.path().join("app")),
            environment: Environment {
                window: viewport,
                os: Os::Linux,
                idiom: Idiom::Terminal,
                locale: Locale::EN_US,
                locale_settings: LocaleSettings::of(Locale::EN_US),
                ..Environment::default()
            },
            ..EngineConfig::new(Root::of::<oprobe::ui::App>())
        };
        let mut app = Headless::start(config).unwrap();
        app.wait_for("id:sidebar").unwrap();
        app
    }
}

/// Where a view is drawn, top edge (root points).
fn top(screen: &nsh_testing::Screen, sel: &str) -> f32 {
    screen
        .layout(sel)
        .unwrap()
        .unwrap_or_else(|| panic!("{sel} is not drawn"))
        .bounds
        .origin
        .y
        .0
}

/// On a terminal the content pages from the keyboard (PageDown, Space, Home/End, j/k) wherever
/// the focus is, and every bar is at least a row high.
#[test]
fn the_terminal_pages_the_content_and_draws_its_bars() {
    let cx = Ctx::new();
    let id = seed_long(&cx, "lab://throttle");
    cx.launch(Some(id.clone()));
    let mut app = cx.start_in_terminal();
    wait_long(&mut app, "id:tiles");
    // Bars are a row high: a thinner one rounds to nothing on the grid.
    let bar = app
        .screen()
        .layout("id:time >> id:stage-bar >> nth=0")
        .unwrap()
        .expect("the time breakdown's bar");
    assert!(bar.bounds.size.height.0 >= 16.0, "{:?}", bar.bounds);
    let y0 = top(app.screen(), "id:tiles");
    app.press_key("pagedown").unwrap();
    app.wait_until("PageDown pages the content", LONG, |sc| {
        top(sc, "id:tiles") < y0 - 160.0
    })
    .unwrap();
    let paged = top(app.screen(), "id:tiles");
    app.press_key("k").unwrap();
    app.wait_until("k scrolls back up", LONG, |sc| top(sc, "id:tiles") > paged)
        .unwrap();
    app.press_key("home").unwrap();
    app.wait_until("Home goes to the top", LONG, |sc| {
        (top(sc, "id:tiles") - y0).abs() < 1.0
    })
    .unwrap();
    app.press_key("space").unwrap();
    app.wait_until("Space pages too", LONG, |sc| {
        top(sc, "id:tiles") < y0 - 160.0
    })
    .unwrap();
    // The sections below the first screen are reachable: End shows the last one.
    app.press_key("end").unwrap();
    app.wait_until("End reaches the connections", LONG, |sc| {
        top(sc, "id:connections") < 40.0 * 16.0
    })
    .unwrap();
}

/// The sections 9.1 added: the capacity, the slowest 1 %'s split, the traffic line, every
/// error code of an API with its errors and throttled columns, and what a range does not
/// recompute says so.
#[test]
fn the_profile_shows_capacity_the_tail_split_traffic_and_whole_run_labels() {
    let cx = Ctx::new();
    let id = seed_long(&cx, "lab://throttle");
    // The CPU chart below is drawn only for a saturated client, and whether the seeded run's
    // client saturated depends on the machine (11.0 CI: a run at load ≈ 5 on 4 cores drew it).
    // The stored run is pinned to an unsaturated client, so the rule is checked on every machine.
    let shown = App::new(cx.paths())
        .show(oprobe::app::RunRef::from(id.as_str()))
        .unwrap();
    let mut run = *shown.full.unwrap();
    run.report.self_stats.client_saturated = false;
    oprobe::store::runs::write_run_file(std::path::Path::new(&shown.path), &run).unwrap();
    cx.launch(Some(id.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:profile");
    wait_long(&mut app, "id:time-tail");
    wait_long(
        &mut app,
        "id:time-tail >> text:The slowest 1% of operations",
    );
    wait_long(&mut app, "id:traffic-line");
    wait_long(&mut app, "id:traffic >> text:/requests per operation$/");
    wait_long(&mut app, "id:requests >> text:Throttled");
    wait_long(&mut app, "id:requests >> text:/ · 503 ×/");
    wait_long(&mut app, "id:retries");
    wait_long(&mut app, "id:capacity");
    wait_long(&mut app, "text:Reused connections");
    // The CPU is drawn only when the client was saturated, and it was not.
    assert!(!has(&app, "id:chart-cpu"));
    // A range: the time breakdown and its slowest 1 % are the range's; retries, connections
    // and traffic say they are the whole run's.
    assert!(!has(&app, "id:whole-run"));
    app.drag("id:chart-goodput", right(160.0), DragOptions::default())
        .unwrap();
    wait_long(&mut app, "id:range-bar");
    wait_long(&mut app, "id:retries >> id:whole-run");
    wait_long(&mut app, "id:connections >> id:whole-run");
    // 9.9 O1: the slowest 1 % is the range's own, not the whole run's.
    wait_long(
        &mut app,
        "id:time-tail >> text:The slowest 1% of operations",
    );
    assert!(!has(&app, "id:time-tail >> text:/whole run$/"));
    // The verb filter applies to the heatmap too.
    app.press("id:range-clear").unwrap();
    app.press("id:verb-filter >> text:stat").unwrap();
    wait_long(&mut app, "text:/^Request latency over time · stat/");
}

/// An open-loop run says what it was asked for and what it achieved, and rules its target.
#[test]
fn an_open_loop_run_shows_its_schedule() {
    let cx = Ctx::new();
    let svc = App::new(cx.paths());
    let req = RunRequest {
        operators: vec!["lab://demo".into()],
        workload: WorkloadInput {
            rate: Some(200.0),
            duration: Some("2s".into()),
            ..small()
        },
        ..Default::default()
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let id = match rt
        .block_on(svc.run(req, EventSink::silent(), Cancel::new()))
        .unwrap()
    {
        RunOutcome::Run(set) => set.runs[0].run_id.clone(),
        RunOutcome::Plan(_) => unreachable!(),
    };
    cx.launch(Some(id));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:chart-goodput");
    // Missed arrivals are a problem of their own over time.
    wait_long(&mut app, "id:timeline >> text:missed arrivals");
    app.press("id:setup").unwrap();
    wait_long(&mut app, "id:setup-schedule");
    wait_long(
        &mut app,
        "id:setup-body >> text:/^target 200\\/s · achieved /",
    );
}

/// Profile `req` with the service layer directly; the run's id.
fn seed_with(cx: &Ctx, req: RunRequest) -> String {
    let rt = tokio::runtime::Runtime::new().unwrap();
    match rt
        .block_on(App::new(cx.paths()).run(req, EventSink::silent(), Cancel::new()))
        .unwrap()
    {
        RunOutcome::Run(set) => set.runs[0].run_id.clone(),
        RunOutcome::Plan(_) => unreachable!(),
    }
}

/// Wait until the store holds `n` runs (the app's run was saved), then until the app lists it.
fn wait_for_runs(cx: &Ctx, app: &mut Headless, n: usize) {
    let svc = App::new(cx.paths());
    app.wait_until(&format!("{n} runs stored"), LONG, |_| {
        svc.list().is_ok_and(|l| l.runs.len() == n)
    })
    .unwrap();
    let newest = svc.list().unwrap().runs[0].id.clone();
    wait_long(app, &format!("id:run-{newest}"));
    // A run is stored before its test data is cleaned up; until then the toolbar has Stop where
    // Run Again is.
    app.wait_for_gone("id:stop", LONG).unwrap();
}

/// The stored runs' specs, oldest first.
fn specs(cx: &Ctx) -> Vec<oprobe::model::RunSpec> {
    svc_specs(cx)
}

/// The specs of the stored runs, oldest first.
fn svc_specs(cx: &Ctx) -> Vec<oprobe::model::RunSpec> {
    let svc = App::new(cx.paths());
    let mut runs = svc.list().unwrap().runs;
    runs.sort_by(|a, b| a.id.cmp(&b.id));
    runs.iter()
        .map(|r| svc.store().load(&r.id).unwrap().report.spec)
        .collect()
}

/// An open-loop workload with its own dataset, seed and key popularity, on an operator with
/// its own HTTP client, layers and read options: nothing of it has a field in New Run.
fn particular(operator: &str) -> RunRequest {
    RunRequest {
        operators: vec![operator.to_owned()],
        workload: WorkloadInput {
            preset: Some("range-reads".into()),
            rate: Some(150.0),
            concurrency: Some(3),
            objects: Some(6),
            object_size: Some("96KiB".into()),
            seed: Some(7),
            access: Some("zipf:1.1".into()),
            duration: Some("600ms".into()),
            warmup: Some("0s".into()),
            ..Default::default()
        },
        set: particular_sets(operator)
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        ..Default::default()
    }
}

/// The operator values of [`particular`]: `memory://` has no HTTP client, so no `http.*` and
/// an operations limit (W10, 11.0: it refuses the HTTP paths).
fn particular_sets(operator: &str) -> &'static [&'static str] {
    if operator.starts_with("memory:") {
        &[
            "layers.retry.max_times=5",
            "layers.concurrent_limit.operations=12",
            "read.gap=64KiB",
        ]
    } else {
        &[
            "http.version=h1",
            "http.keep_alive=false",
            "layers.retry.max_times=5",
            "layers.concurrent_limit.http=12",
            "read.gap=64KiB",
        ]
    }
}

/// Run Again repeats the run as it ran. 9.1 rebuilt it from the New Run form's five fields
/// and a diff of the operator values the Operator page lists: the open-loop rate, the
/// dataset, the seed and the key popularity were lost (the run came back closed-loop on the
/// preset's defaults).
#[test]
fn run_again_repeats_the_whole_run_of_a_lab() {
    let cx = Ctx::new();
    let id = seed_with(&cx, particular("lab://clean"));
    cx.launch(Some(id));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:profile");
    // A lab run starts at once.
    app.press("id:run-again").unwrap();
    wait_for_runs(&cx, &mut app, 2);
    let specs = specs(&cx);
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[1].profile.workload.rate, Some(150.0));
    assert_eq!(specs[1], specs[0], "{}", specs[1].command());
}

/// A real target opens New Run on its plan first: the form shows the run's operator, preset,
/// duration and concurrency, says what else it keeps, and a field changed there changes only
/// that. Another operator is another run: nothing is carried over to it.
#[test]
fn run_again_on_a_real_target_keeps_what_the_form_has_no_field_for() {
    let cx = Ctx::new();
    let id = seed_with(&cx, particular("memory://"));
    cx.launch(Some(id));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:profile");
    app.press("id:run-again").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    wait_long(&mut app, "id:run-again-command");
    wait_long(
        &mut app,
        "text:/^oprobe run memory:\\/\\/ --preset range-reads -c 3 -d 600ms --rate 150 /",
    );
    wait_long(&mut app, "id:run-plan-ready");
    // A longer window, everything else as it ran.
    app.clear("id:run-duration").unwrap();
    app.type_text("id:run-duration", "700ms").unwrap();
    wait_long(&mut app, "text:Review Plan");
    assert!(has(&app, "id:run-again-command"));
    app.press("id:run-start").unwrap();
    wait_long(&mut app, "id:run-plan-ready");
    app.press("id:run-start").unwrap();
    wait_for_runs(&cx, &mut app, 2);
    let specs = specs(&cx);
    assert_eq!(specs.len(), 2);
    let mut expected = specs[0].clone();
    expected.profile.workload.duration = specs[1].profile.workload.duration;
    assert_eq!(specs[1].profile.workload.duration.to_string(), "700ms");
    assert_eq!(specs[1], expected, "{}", specs[1].command());
    // New Run afterwards is a new run, and so is another operator in a run being repeated.
    app.press("id:new-run").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    assert!(!has(&app, "id:run-again-command"));
    app.press_key("Escape").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
    wait_long(&mut app, "id:profile");
    app.press("id:run-again").unwrap();
    wait_long(&mut app, "id:run-again-command");
    app.clear("id:run-operator").unwrap();
    app.type_text("id:run-operator", "lab://clean").unwrap();
    app.wait_for_gone("id:run-again-command", LONG).unwrap();
    app.press_key("Escape").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
    // K1-3. Another preset is another workload on the same operator: the operator's values
    // stay (9.2 dropped them with the rest, so a run on a local endpoint went to the real
    // service), the old workload's rate, dataset and seed go, and the row shows the command
    // the form sends now.
    app.press("id:run-again").unwrap();
    wait_long(&mut app, "id:run-again-command");
    app.press("id:run-preset").unwrap();
    wait_long(&mut app, "text:Listing and stat");
    app.press("text:Listing and stat").unwrap();
    wait_long(
        &mut app,
        "text:/^oprobe run memory:\\/\\/ --preset list-stat -c 3 -d 700ms --set /",
    );
    let command = app
        .screen()
        .texts()
        .into_iter()
        .find(|t| t.starts_with("oprobe run memory://"))
        .unwrap()
        .to_owned();
    for kept in particular_sets("memory://") {
        assert!(command.contains(&format!("--set {kept}")), "{command}");
    }
    for gone in [
        "--rate",
        "--objects",
        "--object-size",
        "--seed",
        "access=",
        "warmup=",
    ] {
        assert!(!command.contains(gone), "{command}");
    }
    // The form changed: its plan is reviewed again, then it runs.
    wait_long(&mut app, "text:Review Plan");
    app.press("id:run-start").unwrap();
    wait_long(&mut app, "id:run-plan-ready");
    app.press("id:run-start").unwrap();
    wait_for_runs(&cx, &mut app, 3);
    let third = &svc_specs(&cx)[2];
    assert_eq!(third.profile.operator, specs[0].profile.operator);
    assert_eq!(third.profile.workload.preset.slug(), "list-stat");
    assert_eq!(third.profile.workload.rate, None);
}

/// 9.9 L2: a production trace has nothing to prove a change on: Operator offers Reproduce in
/// Prove's place, which opens New Run on a workload like the trace's (its mix, its sizes, its
/// concurrency), planned first; the run it starts keeps that workload.
#[test]
fn a_trace_reproduces_its_workload_from_operator() {
    let cx = Ctx::new();
    let file = cx.dir.path().join("prod.oprobe");
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (layer, handle) = oprobe::trace::layer(oprobe::trace::Config::default());
        let op = opendal::Operator::new(opendal::services::Memory::default())
            .unwrap()
            .layer(layer);
        for i in 0..20 {
            op.write(&format!("logs/k{i}"), vec![7u8; 4096])
                .await
                .unwrap();
        }
        for _ in 0..4 {
            for i in 0..20 {
                op.read(&format!("logs/k{i}")).await.unwrap();
            }
        }
        handle.save(&file).unwrap();
    });
    cx.launch(Some(file.to_string_lossy().into_owned()));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:profile");
    app.press_key("ctrl+2").unwrap();
    wait_long(&mut app, "id:operator");
    wait_long(&mut app, "id:reproduce");
    assert!(
        !has(&app, "id:prove-start"),
        "a trace has nothing to prove on"
    );
    // The Prove shortcut on a trace reproduces it too (9.10 B5: it reached core's refusal).
    app.press_key("ctrl+shift+p").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    // The run writes, and what was traced is production: the form names no operator, says
    // which to name, and does not go on without one.
    wait_long(&mut app, "id:reproduce-on");
    app.press("id:run-start").unwrap();
    wait_long(&mut app, "text:/^Enter an operator first/");
    assert!(!has(&app, "id:run-plan-ready"));
    app.type_text("id:run-operator", "memory://").unwrap();
    wait_long(&mut app, "text:/^oprobe run memory:\\/\\/ .*mix=/");
    app.clear("id:run-duration").unwrap();
    app.type_text("id:run-duration", "300ms").unwrap();
    wait_long(&mut app, "text:Review Plan");
    app.press("id:run-start").unwrap();
    wait_long(&mut app, "id:run-plan-ready");
    app.press("id:run-start").unwrap();
    wait_for_runs(&cx, &mut app, 1);
    // The reproduction opens beside its trace, as Verify does (9.11 B2).
    wait_long(&mut app, "id:compare-table");
    let spec = &svc_specs(&cx)[0];
    let mix = &spec.profile.workload.mix;
    // 20 writes and 80 reads of 4 KiB: the trace's mix, not the preset's 60/30/10.
    assert_eq!(mix.len(), 2, "{mix:?}");
    let weight = |write: bool| {
        mix.iter()
            .find(|m| matches!(m.op, oprobe::config::OpKind::Write { .. }) == write)
            .map(|m| m.weight)
    };
    assert_eq!(
        (weight(false), weight(true)),
        (Some(80), Some(20)),
        "{mix:?}"
    );
    // 9.9 L3: the trace opened from outside the store is listed beside the run, and the two
    // compare from the sidebar like any two runs (before/after a rollout).
    let id = App::new(cx.paths()).list().unwrap().runs[0].id.clone();
    let trace_row = format!("id:run-{}", file.to_string_lossy());
    wait_long(&mut app, &trace_row);
    wait_long(&mut app, &format!("id:run-{id}"));
    app.press(&format!("id:run-{id}")).unwrap();
    app.right_click(&trace_row).unwrap();
    app.choose_menu_item("Compare With Selected").unwrap();
    wait_long(&mut app, "id:compare-table");
    wait_long(&mut app, "text:2 runs compared");
}

/// 15.0: a trace of an application that labels its work shows how long a unit takes and the
/// order inside one, in both languages.
#[test]
fn a_labelled_trace_shows_its_units_of_work() {
    let cx = Ctx::new();
    let file = cx.dir.path().join("prod.oprobe");
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (layer, handle) = oprobe::trace::layer(oprobe::trace::Config::default());
        let op = opendal::Operator::new(opendal::services::Memory::default())
            .unwrap()
            .layer(layer);
        op.write("a", vec![7u8; 4096]).await.unwrap();
        for _ in 0..30 {
            oprobe::trace::label("scan", async {
                for i in 0..3u64 {
                    op.read_with("a")
                        .range(i * 100..i * 100 + 50)
                        .await
                        .unwrap();
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            })
            .await;
        }
        handle.save(&file).unwrap();
    });
    cx.launch(Some(file.to_string_lossy().into_owned()));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:units");
    wait_long(&mut app, "text:/^30 units · p50 /");
    wait_long(
        &mut app,
        "text:/^Each: 3.0 operations, 3.0 requests, 3.0 one after another, 2.0 reads/",
    );
    wait_long(&mut app, "id:unit-order");
    wait_long(&mut app, "text:/^The order in one scan /");
    wait_long(&mut app, "text:read sent after another read ended");
    wait_long(&mut app, "id:unit-pace");
    wait_long(&mut app, "text:Units in progress, by what they wait for");
    wait_long(&mut app, "text:/^Each starts when another is done/");
}

/// 11.0 speed budget: a store that changed on disk is re-read off the UI thread, and a list
/// that comes back the same costs the window no work (10.x rebuilt a row per run each time).
#[test]
fn an_unchanged_store_rebuilds_nothing() {
    let cx = Ctx::new();
    let id = cx.seed("memory://");
    copies(&cx, &id, 19);
    cx.launch(Some(id.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:profile");
    wait_long(&mut app, &format!("id:run-{id}"));
    app.idle(Duration::from_millis(500)).unwrap();
    let before = app.work_counts().unwrap();
    // The sidecar rewritten as it was: the store's look changes, its runs do not.
    let side = cx
        .dir
        .path()
        .join("data")
        .join("runs")
        .join(format!("{id}.json"));
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&side, std::fs::read(&side).unwrap()).unwrap();
    // The store is looked at every second, and read off the app's thread.
    let until = std::time::Instant::now() + Duration::from_millis(3000);
    while std::time::Instant::now() < until {
        app.idle(Duration::from_millis(200)).unwrap();
    }
    let after = app.work_counts().unwrap();
    // Nothing at all: a changed run costs a commit (its row's text), an unchanged one none.
    assert_eq!(
        (
            after.commits,
            after.mount_items,
            after.layouts,
            after.text_measures
        ),
        (
            before.commits,
            before.mount_items,
            before.layouts,
            before.text_measures
        ),
        "{before:?} → {after:?}"
    );
}

/// 11.0 speed budget: what opening a run and selecting a range cost the window, in nsh's work
/// counts, so the gains of 11.0 (one model per run, charts made once, the range recomputed off
/// the UI thread) cannot rot unnoticed.
#[test]
fn opening_a_run_and_selecting_a_range_stay_in_budget() {
    let cx = Ctx::new();
    let id = seed_long(&cx, "lab://throttle");
    // A newer run is the one shown first.
    let first = cx.seed("memory://");
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, &format!("id:run-{first}"));
    wait_long(&mut app, &format!("id:run-{id}"));
    wait_long(&mut app, "id:profile");
    app.idle(Duration::from_millis(500)).unwrap();
    let at_rest = app.work_counts().unwrap();
    app.press(&format!("id:run-{id}")).unwrap();
    wait_long(&mut app, "id:chart-goodput");
    while has(&app, "id:rows-pending") {
        app.idle(Duration::from_millis(100)).unwrap();
    }
    app.idle(Duration::from_millis(500)).unwrap();
    let opened = app.work_counts().unwrap();
    app.drag("id:chart-goodput", right(160.0), DragOptions::default())
        .unwrap();
    wait_long(
        &mut app,
        "text:/operations · .* requests in the .* selected/",
    );
    app.idle(Duration::from_millis(500)).unwrap();
    let ranged = app.work_counts().unwrap();
    let cost = |a: &nsh_core::WorkCounts, b: &nsh_core::WorkCounts| {
        (
            b.commits - a.commits,
            b.mount_items - a.mount_items,
            b.layouts - a.layouts,
            b.text_measures - a.text_measures,
        )
    };
    // Measured at 11.0 on a three-second lab run (commits, mount items, layouts, text
    // measures): opening ~(7, 7.7k, 4.2k, 230), a range ~(19, 1.4k, 650, 180). The budgets
    // leave room for the run's own variety, not for a page made twice.
    let within = |what: &str, got: (u64, u64, u64, u64), max: (u64, u64, u64, u64)| {
        assert!(
            got.0 <= max.0 && got.1 <= max.1 && got.2 <= max.2 && got.3 <= max.3,
            "{what} cost {got:?}, over its budget {max:?}"
        );
    };
    within(
        "opening the run",
        cost(&at_rest, &opened),
        (15, 11_000, 6_000, 400),
    );
    within(
        "selecting a range",
        cost(&opened, &ranged),
        (30, 2_500, 1_100, 300),
    );
}

/// 11.0 speed budget: a long history makes only the rows near the viewport (the sidebar made
/// every run's row), and the keyboard still reaches a run far out of view.
#[test]
fn a_long_history_makes_only_the_rows_in_view() {
    let cx = Ctx::new();
    let id = cx.seed("memory://");
    let oldest = copies(&cx, &id, 199)[0].clone();
    cx.launch(Some(id.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, &format!("id:run-{id}"));
    let made = app.screen().count("role:option").unwrap();
    assert!(made < 60, "{made} of 200 rows made");
    assert!(!has(&app, &format!("id:run-{oldest}")));
    // End goes to the oldest run, which scrolls into view.
    app.press(&format!("id:run-{id}")).unwrap();
    app.press_key("end").unwrap();
    wait_long(&mut app, &format!("id:run-{oldest}"));
    assert!(
        app.screen()
            .accessibility_state(&format!("id:run-{oldest}"))
            .unwrap()
            .selected
    );
}

/// `n` older copies of stored run `id` (ids `<day>-000000-0000` up), oldest first: the store
/// lists runs by id, newest first.
fn copies(cx: &Ctx, id: &str, n: u32) -> Vec<String> {
    let runs = cx.dir.path().join("data").join("runs");
    let side = std::fs::read_to_string(runs.join(format!("{id}.json"))).unwrap();
    let file = std::fs::read(runs.join(format!("{id}.oprobe"))).unwrap();
    (0..n)
        .map(|n| {
            let other = format!("{}-000000-{n:04x}", &id[..8]);
            std::fs::write(runs.join(format!("{other}.oprobe")), &file).unwrap();
            std::fs::write(runs.join(format!("{other}.json")), side.replace(id, &other)).unwrap();
            other
        })
        .collect()
}

/// 11.0 speed budget: a run opened again, unchanged on disk, is not read again (its model and
/// rows are kept); only its proves and case are.
#[test]
fn a_run_opened_again_is_not_read_again() {
    let cx = Ctx::new();
    let a = cx.seed("memory://");
    let b = cx.seed("memory://");
    let mut app = cx.start();
    choose(&mut app, "English");
    let open = |app: &mut Headless, id: &str| {
        app.press(&format!("id:run-{id}")).unwrap();
        wait_long(app, "id:profile");
        app.idle(Duration::from_millis(300)).unwrap();
        // However long the first read takes (over 300 ms on a slow runner).
        let until = std::time::Instant::now() + LONG;
        while has(app, "id:rows-pending") {
            assert!(std::time::Instant::now() < until, "{id} has its rows");
            app.idle(Duration::from_millis(100)).unwrap();
        }
        assert!(!has(app, "id:notice"), "{id} opens");
    };
    wait_long(&mut app, &format!("id:run-{a}"));
    open(&mut app, &a);
    open(&mut app, &b);
    // Run a's file, made unreadable with its length and modification time kept: only a read
    // of it would notice.
    let path = cx
        .dir
        .path()
        .join("data")
        .join("runs")
        .join(format!("{a}.oprobe"));
    let meta = std::fs::metadata(&path).unwrap();
    std::fs::write(&path, vec![0u8; meta.len() as usize]).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(meta.modified().unwrap())
        .unwrap();
    open(&mut app, &a);
}

/// A slow read keeps what shows: the run shown before stays until the next has been read,
/// dimmed with the read's progress once it takes a while (Profile, Operator and Compare alike;
/// 10.x blanked Profile and Compare with "Loading…", and Operator showed no sign).
#[test]
fn a_slow_read_keeps_the_page_and_shows_its_progress() {
    let cx = Ctx::new();
    let a = cx.seed("lab://demo");
    let b = cx.seed("lab://demo");
    let hold = std::sync::Arc::new(AtomicBool::new(false));
    let mut app = cx.start_holding_reads(&hold);
    choose(&mut app, "English");
    wait_long(&mut app, &format!("id:run-{b}"));
    wait_long(&mut app, "text:Where the time went");
    assert!(!has(&app, "id:loading"));
    hold.store(true, Ordering::Relaxed);
    app.press(&format!("id:run-{a}")).unwrap();
    // The page of the run before stays (not blanked), and the read's progress shows.
    assert!(
        has(&app, "id:profile"),
        "the page stays while the next is read"
    );
    wait_long(&mut app, "id:loading");
    assert!(has(&app, "id:profile"), "dimmed, not gone");
    assert!(has(&app, "role:progressbar[Loading…]"));
    // Operator too.
    app.press_key("ctrl+2").unwrap();
    wait_long(&mut app, "id:operator");
    assert!(has(&app, "id:loading"));
    hold.store(false, Ordering::Relaxed);
    app.wait_for_gone("id:loading", LONG).unwrap();
    wait_long(&mut app, "id:operator");
    app.press_key("ctrl+1").unwrap();
    wait_long(&mut app, "id:profile");
    // Compare: nothing to keep from one run, so its progress shows alone until it is read.
    hold.store(true, Ordering::Relaxed);
    app.hold_keys("ctrl", true).unwrap();
    app.press(&format!("id:run-{b}")).unwrap();
    app.hold_keys("ctrl", false).unwrap();
    wait_long(&mut app, "id:loading");
    assert!(!has(&app, "id:compare-table"));
    hold.store(false, Ordering::Relaxed);
    wait_long(&mut app, "id:compare-table");
    app.wait_for_gone("id:loading", LONG).unwrap();
}

/// The commands the app sent so far that `f` picks out.
fn sent<T>(app: &Headless, f: impl Fn(&nsh_core::Command) -> Option<T>) -> Vec<T> {
    app.screen()
        .commands()
        .iter()
        .filter_map(|(_, c)| f(c))
        .collect()
}

fn notification(c: &nsh_core::Command) -> Option<NotificationCommand> {
    match c {
        nsh_core::Command::Notification(n) => Some(n.clone()),
        _ => None,
    }
}

fn desktop(c: &nsh_core::Command) -> Option<DesktopCommand> {
    match c {
        nsh_core::Command::Desktop(d) => Some((**d).clone()),
        _ => None,
    }
}

/// The application menu as the app last set it.
fn menu_bar(app: &Headless) -> Vec<nsh_core::desktop::MenuItem> {
    sent(app, desktop)
        .into_iter()
        .filter_map(|d| match d {
            DesktopCommand::SetMenu(Some(items)) => Some(items.to_vec()),
            _ => None,
        })
        .next_back()
        .expect("the app sets its menu bar")
}

/// The items of submenu `label` of a menu bar.
fn submenu(bar: &[nsh_core::desktop::MenuItem], label: &str) -> Vec<nsh_core::desktop::MenuItem> {
    bar.iter()
        .find_map(|m| match m {
            nsh_core::desktop::MenuItem::Submenu {
                label: l, items, ..
            } if l == label => Some(items.to_vec()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no menu {label}: {bar:?}"))
}

/// The label of an action item.
fn action_label(item: &nsh_core::desktop::MenuItem) -> Option<String> {
    match item {
        nsh_core::desktop::MenuItem::Action(a) => Some(a.label.clone()),
        _ => None,
    }
}

/// The window's title as the app last set it.
fn window_title(app: &Headless) -> Option<String> {
    sent(app, desktop)
        .into_iter()
        .filter_map(|d| match d {
            DesktopCommand::OpenWindow(w) => w.options.attributes.title.clone(),
            DesktopCommand::SetAttributes(a) => a.title.clone(),
            _ => None,
        })
        .next_back()
}

/// §5 native 1: a job asks for notifications when it starts (macOS shows none until asked);
/// one that ends with the window in the background notifies, and the Dock's badge counts the
/// jobs that ended unseen until the window comes back; pressing the notification opens its
/// run.
#[test]
fn a_job_ending_in_the_background_notifies_badges_and_opens_from_the_notification() {
    let cx = Ctx::new();
    let first = cx.seed("memory://");
    let mut app = cx.start_with(Os::MacOs, |e| e.notifications = true);
    wait_long(&mut app, &format!("id:run-{first}"));
    app.press_key("cmd+n").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    app.clear("id:run-operator").unwrap();
    app.type_text("id:run-operator", "lab://demo").unwrap();
    app.type_text("id:run-duration", "2s").unwrap();
    app.press("id:run-start").unwrap();
    assert!(
        sent(&app, notification)
            .iter()
            .any(|n| matches!(n, NotificationCommand::Permission { ask: true, .. })),
        "a job asks for notifications as it starts"
    );
    // The job's status reads as a progress bar.
    wait_long(&mut app, "id:job-status");
    assert!(has(&app, "id:job-status >> role:progressbar"));
    // The window goes to the background (Settings is a window of its own on macOS).
    app.press_key("cmd+,").unwrap();
    wait_long(&mut app, "id:settings-dialog");
    let until = std::time::Instant::now() + LONG;
    let shown = loop {
        let shown: Vec<String> = sent(&app, notification)
            .into_iter()
            .filter_map(|n| match n {
                NotificationCommand::Show { notification, .. } => Some(notification.id),
                _ => None,
            })
            .collect();
        if !shown.is_empty() {
            break shown;
        }
        assert!(std::time::Instant::now() < until, "no notification");
        app.idle(Duration::from_millis(100)).unwrap();
    };
    let id = App::new(cx.paths()).list().unwrap().runs[0].id.clone();
    assert_ne!(id, first);
    assert_eq!(shown, vec![format!("run:{id}")]);
    assert!(sent(&app, notification).contains(&NotificationCommand::SetBadge(1)));
    // Back in front: the badge clears.
    app.press_window_close("settings").unwrap();
    app.wait_for_gone("id:settings-dialog", LONG).unwrap();
    app.idle(Duration::from_millis(100)).unwrap();
    assert_eq!(
        sent(&app, notification)
            .into_iter()
            .rfind(|n| matches!(n, NotificationCommand::SetBadge(_))),
        Some(NotificationCommand::SetBadge(0))
    );
    // Pressing the notification opens its run.
    app.press(&format!("id:run-{first}")).unwrap();
    let selected = |app: &Headless, id: &str| {
        app.screen()
            .accessibility_state(&format!("id:run-{id}"))
            .unwrap()
            .selected
    };
    assert!(selected(&app, &first) && !selected(&app, &id));
    app.engine().control().dispatch_event(
        nsh_core::ROOT_ID,
        nsh_core::EventKind::Notification,
        nsh_core::EventPayload::Map(vec![(
            nsh_core::notifications::NotificationEvent::PRESSED,
            nsh_core::PayloadValue::Str(format!("run:{id}")),
        )]),
    );
    let until = std::time::Instant::now() + LONG;
    while !selected(&app, &id) {
        assert!(std::time::Instant::now() < until, "the press opens its run");
        app.idle(Duration::from_millis(50)).unwrap();
    }
}

/// §5 native 2: the sidebar's listbox names its cursor row (↑/↓ are heard), its groups are
/// headers, the toolbar is one, Profile's sections are headers with a level, and Compare's
/// table is a table of rows and cells.
#[test]
fn screen_readers_hear_the_cursor_the_headings_and_the_tables() {
    let cx = Ctx::new();
    let a = cx.seed("memory://");
    let b = cx.seed("memory://");
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, &format!("id:run-{b}"));
    wait_long(&mut app, "text:Where the time went");
    app.press(&format!("id:run-{b}")).unwrap();
    app.press_key("down").unwrap();
    let screen = app.screen();
    assert_eq!(
        screen.active_descendant("id:sidebar-list").unwrap(),
        Some(screen.id(&format!("id:run-{a}")).unwrap()),
        "the cursor row is the listbox's active descendant"
    );
    assert!(has(&app, "role:header[memory://]"), "a group is a header");
    assert!(has(&app, "role:toolbar"));
    wait_long(&mut app, "role:header[Where the time went]");
    assert_eq!(
        app.screen()
            .accessibility_level("role:header[Where the time went]")
            .unwrap(),
        Some(2)
    );
    app.press_key("shift+up").unwrap();
    wait_long(&mut app, "id:compare-table");
    assert!(has(&app, "id:compare-table >> role:table"));
    assert!(app.screen().count("id:compare-table >> role:row").unwrap() >= 3);
    assert!(app.screen().count("id:compare-table >> role:cell").unwrap() >= 4);
}

/// §5 native 3: Shift+F10 opens the list's context menu for its cursor row, F10 the primary
/// menu, F1 the documentation; the focus comes back to the list after a context menu, an
/// alert or a dialog closes; and typing any character finds a run (10.x: a–z and 0–9 only).
#[test]
fn the_keyboard_reaches_menus_help_and_comes_back_to_the_list() {
    let cx = Ctx::new();
    let a = cx.seed("memory://");
    let b = cx.seed("lab://demo");
    let c = cx.seed("memory://");
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, &format!("id:run-{c}"));
    let selected = |app: &Headless, id: &str| {
        app.screen()
            .accessibility_state(&format!("id:run-{id}"))
            .unwrap()
            .selected
    };
    // Grouped under their operator, newest group first: c and a (memory://), then b.
    app.press(&format!("id:run-{c}")).unwrap();
    // Shift+F10: the context menu of the cursor row; closed, the focus is the list's again.
    app.press_key("shift+f10").unwrap();
    let labels: Vec<String> = app
        .menu()
        .expect("Shift+F10 opens the context menu")
        .iter()
        .map(|e| format!("{e:?}"))
        .collect();
    assert!(
        labels.iter().any(|l| l.contains("Copy Run ID")),
        "{labels:?}"
    );
    app.close_menu().unwrap();
    app.press_key("down").unwrap();
    assert!(selected(&app, &a), "the list has the focus after the menu");
    // An alert (Delete) and a dialog (New Run) give it back too.
    app.answer_dialogs_myself();
    app.press_key("Delete").unwrap();
    app.answer_dialog(DialogAnswer::Press("Cancel".into()))
        .unwrap();
    app.press_key("down").unwrap();
    assert!(selected(&app, &b), "the list has the focus after the alert");
    app.press_key("ctrl+n").unwrap();
    wait_long(&mut app, "id:new-run-dialog");
    app.press_key("Escape").unwrap();
    app.wait_for_gone("id:dialog", LONG).unwrap();
    app.press_key("up").unwrap();
    assert!(
        selected(&app, &a),
        "the list has the focus after the dialog"
    );
    // Typing a character no key names (upper case, punctuation) finds a run.
    app.press(&format!("id:run-{c}")).unwrap();
    app.press_char("L").unwrap();
    assert!(selected(&app, &b), "L finds lab://demo");
    // F10 opens the primary menu in the window; F1 the documentation.
    app.press_key("f10").unwrap();
    assert!(app.menu().is_some(), "F10 opens the primary menu");
    app.close_menu().unwrap();
    app.press_key("f1").unwrap();
    app.idle(Duration::from_millis(100)).unwrap();
    assert!(
        app.screen()
            .opened_urls()
            .iter()
            .any(|u| u.contains("/docs")),
        "{:?}",
        app.screen().opened_urls()
    );
}

/// §5 native 4 and 6: the window's title names the run and its operator; the run selected
/// last is selected again at the next start, and Linux remembers the window's size.
#[test]
fn the_window_names_its_run_and_comes_back_as_it_was_left() {
    let cx = Ctx::new();
    let a = cx.seed("memory://");
    let b = cx.seed("memory://");
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, &format!("id:run-{b}"));
    wait_long(&mut app, "id:profile");
    app.press(&format!("id:run-{a}")).unwrap();
    wait_long(&mut app, &format!("text:{a}"));
    app.idle(Duration::from_millis(200)).unwrap();
    let title = window_title(&app).unwrap_or_default();
    assert!(title.contains(&a) && title.contains("memory://"), "{title}");
    app.set_viewport(Size::new(Points(1100.0), Points(700.0)))
        .unwrap();
    app.idle(Duration::from_millis(600)).unwrap();
    drop(app);
    let mut app = cx.start();
    wait_long(&mut app, &format!("id:run-{a}"));
    wait_long(&mut app, &format!("text:{a}"));
    assert!(
        app.screen()
            .accessibility_state(&format!("id:run-{a}"))
            .unwrap()
            .selected,
        "the run selected last"
    );
    let size = sent(&app, desktop).into_iter().find_map(|d| match d {
        DesktopCommand::OpenWindow(w) if w.options.id == "main" => w.options.default_size,
        _ => None,
    });
    assert_eq!(size, Some(Size::new(Points(1100.0), Points(700.0))));
}

/// §5 native 5: a deleted run comes back with Ctrl+Z (Edit ▸ Undo Delete), and a delete
/// selects the neighbouring run rather than the newest.
#[test]
fn a_delete_selects_its_neighbour_and_undoes_with_the_keyboard() {
    let cx = Ctx::new();
    let a = cx.seed("memory://");
    let b = cx.seed("memory://");
    let c = cx.seed("memory://");
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, &format!("id:run-{c}"));
    app.press(&format!("id:run-{b}")).unwrap();
    app.answer_dialogs_myself();
    app.press_key("Delete").unwrap();
    app.answer_dialog(DialogAnswer::Press("Delete".into()))
        .unwrap();
    app.wait_for_gone(&format!("id:run-{b}"), LONG).unwrap();
    wait_long(&mut app, &format!("text:{a}"));
    assert!(
        app.screen()
            .accessibility_state(&format!("id:run-{a}"))
            .unwrap()
            .selected,
        "the neighbour, not the newest"
    );
    let edit = submenu(&menu_bar(&app), "Edit");
    assert!(
        edit.iter()
            .any(|i| action_label(i).as_deref() == Some("Undo Delete")),
        "{edit:?}"
    );
    app.press_key("ctrl+z").unwrap();
    wait_long(&mut app, &format!("id:run-{b}"));
    assert_eq!(App::new(cx.paths()).list().unwrap().runs.len(), 3);
}

/// §5 native 7: macOS's Window menu is the Window menu (10.x's File ▸ Close made File the
/// one the system adds its windows to), and full screen reads Enter or Exit Full Screen.
#[test]
fn the_macos_menus_have_the_systems_window_menu_and_full_screen() {
    let cx = Ctx::new();
    let mut app = cx.start_on(Os::MacOs, Locale::EN_US);
    wait_long(&mut app, "text:No runs yet");
    let bar = menu_bar(&app);
    let window = bar.iter().position(
        |m| matches!(m, nsh_core::desktop::MenuItem::Submenu { label, .. } if label == "Window"),
    );
    assert_eq!(
        nsh_core::desktop::MenuItem::window_menu(&bar),
        window,
        "{bar:?}"
    );
    let view = submenu(&bar, "View");
    assert!(
        view.iter()
            .any(|i| action_label(i).as_deref() == Some("Enter Full Screen")),
        "{view:?}"
    );
    // ⌘W still closes the window.
    let file = submenu(&bar, "File");
    assert!(
        file.iter()
            .any(|i| action_label(i).as_deref() == Some("Close Window")),
        "{file:?}"
    );
}

/// §5 native 8: a dialog dims the window with black (10.x lightened a dark window with its
/// foreground), and not at all on macOS, whose sheets do not dim.
#[test]
fn a_dialog_dims_the_window_with_black_and_not_on_macos() {
    let cx = Ctx::new();
    for (os, dims) in [(Os::Linux, true), (Os::Windows, true), (Os::MacOs, false)] {
        let mut app = cx.start_with(os, |e| {
            e.color_scheme = nsh_core::platform::ColorScheme::Dark
        });
        app.press_key(if os == Os::MacOs { "cmd+n" } else { "ctrl+n" })
            .unwrap();
        wait_long(&mut app, "id:dialog-scrim");
        let bg = app
            .screen()
            .view_style("id:dialog-scrim")
            .unwrap()
            .and_then(|v| v.background_color)
            .unwrap_or(0);
        let (rgb, alpha) = (bg >> 8, bg & 0xff);
        if dims {
            assert_eq!(rgb, 0, "{os:?}: black, {bg:08x}");
            assert!((64..=90).contains(&alpha), "{os:?}: about 30 %, {bg:08x}");
        } else {
            assert_eq!(alpha, 0, "{os:?}: no dimming, {bg:08x}");
        }
    }
}

/// Polish: the New Run form names workloads by name, gives Concurrency a row of its own, and
/// its buttons and the content's inset are the platform's (34 pt on GNOME, 32 on Windows;
/// a 20 pt inset).
#[test]
fn new_run_names_workloads_and_controls_have_the_platforms_size() {
    let cx = Ctx::new();
    let id = cx.seed("memory://");
    for (os, h) in [(Os::Linux, 34.0), (Os::Windows, 32.0)] {
        let mut app = cx.start_on(os, Locale::EN_US);
        choose(&mut app, "English");
        wait_long(&mut app, &format!("id:run-{id}"));
        wait_long(&mut app, "id:profile");
        wait_long(&mut app, "id:tiles");
        let (profile, tiles) = (
            app.screen().layout("id:profile").unwrap().unwrap(),
            app.screen().layout("id:tiles").unwrap().unwrap(),
        );
        assert_eq!(
            tiles.bounds.origin.x.0 - profile.bounds.origin.x.0,
            20.0,
            "{os:?}: the content's inset"
        );
        app.press_key("ctrl+n").unwrap();
        wait_long(&mut app, "id:new-run-dialog");
        wait_long(&mut app, "id:run-preset >> text:Small files");
        assert!(has(&app, "id:row-concurrency >> id:run-concurrency"));
        let cancel = app.screen().layout("id:dialog-cancel").unwrap().unwrap();
        assert_eq!(
            cancel.bounds.size.height.0, h,
            "{os:?}: a push button's height"
        );
        app.press_key("Escape").unwrap();
        app.wait_for_gone("id:dialog", LONG).unwrap();
    }
}

/// Polish: a run's context menu has a symbol beside its items.
#[test]
fn context_menus_have_symbols() {
    let cx = Ctx::new();
    let id = cx.seed("memory://");
    let mut app = cx.start_on(Os::Windows, Locale::EN_US);
    wait_long(&mut app, &format!("id:run-{id}"));
    app.right_click(&format!("id:run-{id}")).unwrap();
    let items = sent(&app, desktop)
        .into_iter()
        .filter_map(|d| match d {
            DesktopCommand::PopupMenu { items, .. } => Some(items.to_vec()),
            _ => None,
        })
        .next_back()
        .expect("a context menu");
    let with_icon = items
        .iter()
        .filter(|i| matches!(i, nsh_core::desktop::MenuItem::Action(a) if a.icon.is_some()))
        .count();
    assert!(with_icon >= 4, "{items:?}");
}

/// C3 (11.1): a throttled request's bar marks where the wait the service asked for
/// (`Retry-After`) ends, after the bar.
#[test]
fn a_throttled_requests_bar_marks_the_wait_it_was_asked_for() {
    let cx = Ctx::new();
    let id = seed_long(&cx, "lab://throttle");
    cx.launch(Some(id));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:profile");
    wait_long(&mut app, "id:slowest >> id:mark-retry-after");
}

/// Where a view ends, right edge (root points).
fn right_edge(app: &Headless, sel: &str) -> f32 {
    let b = app
        .screen()
        .layout(sel)
        .unwrap()
        .unwrap_or_else(|| panic!("{sel} is not drawn"))
        .bounds;
    b.origin.x.0 + b.size.width.0
}

/// Where a view ends, bottom edge (root points).
fn bottom_edge(app: &Headless, sel: &str) -> f32 {
    let b = app
        .screen()
        .layout(sel)
        .unwrap()
        .unwrap_or_else(|| panic!("{sel} is not drawn"))
        .bounds;
    b.origin.y.0 + b.size.height.0
}

/// 18.3: a prove's progress, then its verdict and what to do next, begin the Operator page; the
/// sidebar and the case line say *proving* while it runs, and lead back to it. 18.2 showed all
/// of it below the page's controls, more than a screen down.
#[test]
fn a_prove_begins_its_page_and_the_case_follows_it() {
    let cx = Ctx::new();
    let id = seed_retried(&cx);
    cx.launch(Some(id.clone()));
    let mut app = cx.start();
    choose(&mut app, "English");
    // Found: the case line names the next step and takes it.
    wait_long(&mut app, "id:case-prove");
    app.press_key("ctrl+2").unwrap();
    wait_long(&mut app, "id:operator");
    app.clear("id:prove-budget").unwrap();
    app.type_text("id:prove-budget", "3m").unwrap();
    app.press_key("ctrl+1").unwrap();
    wait_long(&mut app, "id:case-prove");
    app.press("id:case-prove").unwrap();
    wait_long(&mut app, "id:prove-progress");
    app.wait_until("the page goes to its top", LONG, |sc| {
        let y = top(sc, "id:prove-outcome");
        (0.0..200.0).contains(&y)
    })
    .unwrap();
    assert!(
        top(app.screen(), "id:prove-outcome") < top(app.screen(), "id:prove-start"),
        "the prove under way comes before the controls"
    );
    wait_long(&mut app, &format!("id:case-{id}"));
    wait_long(&mut app, "text:proving");
    app.press_key("ctrl+1").unwrap();
    wait_long(&mut app, "id:case-proof");
    app.press("id:case-proof").unwrap();
    wait_long(&mut app, "id:prove-outcome");
    wait_long(&mut app, "id:prove-verdict");
    assert!(top(app.screen(), "id:prove-verdict") < top(app.screen(), "id:prove-start"));
    app.wait_for_gone("text:proving", LONG).unwrap();
}

/// 18.3: at 1000 points wide no number of the tiles and no column of the requests table is cut.
#[test]
fn a_narrow_window_cuts_no_number_and_no_column() {
    let cx = Ctx::new();
    let id = seed_retried(&cx);
    cx.launch(Some(id));
    for width in [1000.0, 1280.0] {
        let mut app = cx.start_wide(width);
        choose(&mut app, "English");
        wait_long(&mut app, "id:requests >> role:table");
        let table = right_edge(&app, "id:requests >> role:table");
        assert!(table <= width, "{width}: the table ends at {table}");
        let last = right_edge(&app, "id:requests >> text:/Bytes|Down/");
        assert!(last <= width - 20.0, "{width}: a column ends at {last}");
        for t in ["Goodput", "p99.9"] {
            let tile = right_edge(&app, &format!("id:tiles >> text:{t}"));
            assert!(tile <= width - 20.0, "{width}: {t} ends at {tile}");
        }
    }
}

/// 18.3: a finding's buttons are on one line, and Prove stands out.
#[test]
fn a_findings_buttons_share_a_line() {
    let cx = Ctx::new();
    let id = seed_retried(&cx);
    cx.launch(Some(id));
    let mut app = cx.start();
    choose(&mut app, "English");
    wait_long(&mut app, "id:examples-throttling");
    wait_long(&mut app, "id:rows-throttling");
    assert_eq!(
        top(app.screen(), "id:examples-throttling"),
        top(app.screen(), "id:rows-throttling")
    );
}

/// 18.3: a small terminal keeps the toolbar's last button and a dialog's buttons on screen: the
/// plan of a target of your own scrolls above them. 18.2 lost ☰ at 80 columns, and Run under
/// the last row.
#[test]
fn a_small_terminal_keeps_its_buttons() {
    let cx = Ctx::new();
    let id = cx.seed("memory://");
    for (cols, rows) in [(80, 24), (50, 18)] {
        let (w, h) = (f32::from(cols) * 8.0, f32::from(rows) * 16.0);
        cx.launch(Some(id.clone()));
        let mut app = cx.start_in_terminal_of(cols, rows);
        wait_long(&mut app, "id:tiles");
        assert!(right_edge(&app, "id:primary-menu") <= w);
        // When a run was is on its one row.
        if cols == 80 {
            assert!(has(&app, &format!("id:time-{id}")));
        }
        app.press_key("ctrl+n").unwrap();
        wait_long(&mut app, "id:new-run-dialog");
        app.clear("id:run-operator").unwrap();
        app.type_text("id:run-operator", "memory://").unwrap();
        wait_long(&mut app, "text:Review Plan");
        assert!(bottom_edge(&app, "id:run-start") <= h, "{cols}x{rows}");
        app.press("id:run-start").unwrap();
        wait_long(&mut app, "id:run-plan-ready");
        assert!(bottom_edge(&app, "id:run-start") <= h, "{cols}x{rows}");
        app.press_key("Escape").unwrap();
        app.wait_for_gone("id:dialog", LONG).unwrap();
        // A job in the toolbar gives way to its buttons.
        app.press_key("ctrl+n").unwrap();
        wait_long(&mut app, "id:new-run-dialog");
        app.clear("id:run-operator").unwrap();
        app.type_text("id:run-operator", "lab://demo").unwrap();
        app.type_text("id:run-duration", "60s").unwrap();
        app.press("id:run-start").unwrap();
        wait_long(&mut app, "id:stop");
        assert!(right_edge(&app, "id:primary-menu") <= w, "{cols}x{rows}");
        app.press("id:stop").unwrap();
        app.wait_for_gone("id:stop", LONG).unwrap();
    }
}

/// 18.3: in a terminal the shortcuts it can send work, its menu names only those, and Quit is in
/// it. 18.2's menu showed Ctrl+1 and Ctrl+, , which no terminal sends.
#[test]
fn a_terminals_shortcuts_are_ones_it_can_send() {
    let cx = Ctx::new();
    let id = cx.seed("memory://");
    cx.launch(Some(id));
    let mut app = cx.start_in_terminal();
    wait_long(&mut app, "id:profile");
    app.press_key("alt+2").unwrap();
    wait_long(&mut app, "id:operator");
    app.press_key("alt+1").unwrap();
    wait_long(&mut app, "id:profile");
    app.press_key("ctrl+k").unwrap();
    wait_long(&mut app, "text:Commands");
    app.press_key("Escape").unwrap();
    app.press_key("f10").unwrap();
    let menu = format!("{:?}", app.menu().expect("F10 opens the menu"));
    assert!(menu.contains("Quit"), "{menu}");
    assert!(
        !menu.to_lowercase().contains("ctrl+,") && !menu.to_lowercase().contains("ctrl+1"),
        "{menu}"
    );
}

/// 18.3: a terminal has no file dialog: saving the operator asks for a path in one of the app's
/// own. 18.2 had no way to save there.
#[test]
fn a_terminal_saves_the_operator_to_a_path() {
    let cx = Ctx::new();
    let id = cx.seed("lab://clean");
    {
        let svc = App::new(cx.paths());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let req = oprobe::app::ProveRequest {
            run: id.clone(),
            with: vec!["layers.retry.jitter=on".into()],
            trial_duration: Some("300ms".into()),
            pairs: 3,
            budget: Some("2m".into()),
            ..Default::default()
        };
        rt.block_on(svc.prove(req, EventSink::silent(), Cancel::new()))
            .unwrap();
    }
    cx.store_verdict("improved");
    cx.launch(Some(id));
    let mut app = cx.start_in_terminal();
    wait_long(&mut app, "id:case-save");
    app.press("id:case-save").unwrap();
    wait_long(&mut app, "id:path-dialog");
    // A path that cannot be written: the dialog stays, with the reason.
    std::fs::write(cx.dir.path().join("file"), "").unwrap();
    app.clear("id:path").unwrap();
    app.type_text(
        "id:path",
        cx.dir.path().join("file/op.toml").to_str().unwrap(),
    )
    .unwrap();
    app.press("id:path-ok").unwrap();
    wait_long(&mut app, "id:path-error");
    let to = cx.dir.path().join("mine.toml");
    app.clear("id:path").unwrap();
    app.type_text("id:path", to.to_str().unwrap()).unwrap();
    app.press("id:path-ok").unwrap();
    app.wait_for_gone("id:path-dialog", LONG).unwrap();
    let saved = std::fs::read_to_string(&to).unwrap();
    assert!(saved.contains("jitter = true"), "{saved}");
}

/// 18.3: what core says in English reads in Chinese too: a finding's advice and how compared runs
/// differ.
#[test]
fn cores_sentences_read_in_chinese() {
    let cx = Ctx::new();
    let a = cx.seed("memory://");
    let b = cx.seed("lab://clean");
    let mut app = cx.start_in(Locale::parse("zh-CN").unwrap());
    wait_long(&mut app, &format!("id:run-{b}"));
    app.press(&format!("id:run-{b}")).unwrap();
    app.press_key("down").unwrap();
    app.press(&format!("id:run-{a}")).unwrap();
    app.press_key("shift+up").unwrap();
    wait_long(&mut app, "id:compare-differences");
    wait_long(&mut app, "text:/服务.*不同/");
    assert!(
        !has(&app, "text:/differs in/"),
        "{:?}",
        app.screen().texts()
    );
}

/// The sidebar's list is one Tab stop, however many runs it holds: the next Tab leaves it, so
/// its arrows move the selection no longer.
#[test]
fn the_list_of_runs_is_one_tab_stop() {
    let cx = Ctx::new();
    let old = cx.seed("memory://");
    next_second(&old);
    let new = cx.seed("memory://");
    cx.launch(Some(new.clone()));
    let mut app = cx.start_in_terminal();
    let title = |id: &str| format!("role:toolbar >> text:{id}");
    wait_long(&mut app, &title(&new));
    // The button that hides the sidebar, then the list.
    app.press_key("Tab").unwrap();
    app.press_key("Tab").unwrap();
    app.press_key("Down").unwrap();
    wait_long(&mut app, &title(&old));
    app.press_key("Up").unwrap();
    wait_long(&mut app, &title(&new));
    app.press_key("Tab").unwrap();
    app.press_key("Down").unwrap();
    app.idle(Duration::from_millis(300)).unwrap();
    assert!(has(&app, &title(&new)), "{:?}", app.screen().texts());
}
