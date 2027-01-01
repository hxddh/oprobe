//! The app's state (signals) and its only writers. Every action calls the service layer:
//! `App::list`/`show`/`plan`/`trash`/`restore` through [`crate::ui::data`] or directly,
//! `App::run`/`prove` through [`crate::ui::jobs`]. Settings (the language, the sidebar, the
//! page, recent operator files) persist in the app's storage.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use nsh_core::element::desktop::{WindowRef, quit};
use nsh_core::prelude::*;
use nsh_core::storage::Storage;

use crate::app::{App, ProveObjective, ProveRequest, RunForm, RunRef, RunRequest, TrashedRuns};
use crate::operator::resolve::{quote_operator_arg, split_operators};
use crate::ui::data::{self, PlanView, ProfileModel, RunRow};
use crate::ui::i18n::{self, Lang};
use crate::ui::jobs::{self, Job, Outcome, State};
use crate::ui::kit::Tone;

/// The two views of one selected run (the toolbar's segmented control). Two or more selected
/// runs show Compare instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Profile,
    Operator,
}

impl Page {
    pub const ALL: [Page; 2] = [Page::Profile, Page::Operator];

    pub fn key(self) -> &'static str {
        match self {
            Page::Profile => "nav.profile",
            Page::Operator => "nav.operator",
        }
    }
}

/// How a press on a sidebar row changes the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Select {
    /// A plain press: this run alone.
    Only,
    /// With the platform's modifier (⌘ / Ctrl): add it or take it out.
    Toggle,
    /// With Shift: every run from the last one picked to this one.
    Extend,
}

/// The dialog on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    NewRun,
    /// Find a finding, a command or a run (mod+K).
    Find,
    /// Settings: a window of its own on macOS (not modal), a preferences dialog elsewhere.
    Settings,
    /// About oprobe (macOS shows the system's About panel instead).
    About,
    /// The plan of a prove on a real target ([`Store::prove_plan`]), before it starts.
    Prove,
    /// A terminal has no file dialog: the path of a file to open or to save to.
    Path(PathFor),
    /// Asks before deleting these runs (on a terminal; a window asks with the system's alert).
    Delete(Vec<String>),
    /// Quitting waits for the jobs it stopped ([`Store::quitting`]): it closes when the app
    /// quits.
    Quitting,
}

/// What the path asked for on a terminal is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathFor {
    /// A run, prove or operator file to open.
    Open,
    /// The operator file the proven change ([`Store::save_ask`]) is saved to.
    Save,
}

/// Quitting waits for the jobs it stopped: how long it has, what it still waits for, and
/// whether it has given up on them (`STOP_GRACE` passed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quitting {
    pub waited_s: u64,
    pub left: Vec<jobs::Left>,
    pub gave_up: bool,
}

/// Where the keyboard moves the selection in the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Prev,
    Next,
    First,
    Last,
}

/// The plan of the New Run form for a real target (`App::plan`), shown before Run.
#[derive(Clone, Debug, PartialEq)]
pub enum PlanState {
    Planning,
    Ready(Rc<PlanView>),
    Failed(String),
}

/// The four workload presets (design v6 §8).
pub const PRESETS: [&str; 6] = [
    "small-files",
    "large-objects",
    "range-reads",
    "list-stat",
    "lake",
    "dataset",
];

/// The lab scenarios the Runs view offers for a first, offline run.
pub const LAB: [&str; 6] = [
    "demo",
    "throttle",
    "stragglers",
    "bandwidth",
    "flaky",
    "ratelimit",
];

const SETTINGS_KEY: &str = "oprobe.settings";
/// The sidebar's width: its default and the range a drag keeps it in.
pub const SIDEBAR_W: f32 = 248.0;
pub const SIDEBAR_MIN: f32 = 200.0;
pub const SIDEBAR_MAX: f32 = 420.0;
/// How many operator files New Run remembers.
const RECENT_MAX: usize = 6;

/// What the app starts with: where runs and the config file are (tests point them at a
/// temporary directory), a run to open, and how long quitting waits for the jobs it stops
/// (`None`: `STOP_GRACE`; tests give up at once).
#[derive(Clone, Debug, Default)]
pub struct Launch {
    pub paths: Option<crate::store::Paths>,
    pub open: Option<String>,
    pub stop_grace: Option<Duration>,
    /// While it holds `true`, reading a run waits (tests: a slow disk, to see what the window
    /// shows meanwhile).
    pub hold_reads: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// The same for the rows of a run whose report is shown already.
    pub hold_rows: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

static LAUNCH: std::sync::Mutex<Option<Launch>> = std::sync::Mutex::new(None);

/// Set the launch options before the app starts (again before each start, in tests).
pub fn set_launch(l: Launch) {
    *LAUNCH.lock().unwrap_or_else(|e| e.into_inner()) = Some(l);
}

fn launch() -> Launch {
    LAUNCH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

/// The new-run form.
#[derive(Clone, Copy)]
pub struct Form {
    /// One or more operators (URLs, op.toml files, configured names), space separated.
    pub operator: Signal<String>,
    pub preset: Signal<&'static str>,
    pub duration: Signal<String>,
    pub concurrency: Signal<String>,
    /// Existing prefix to read without writing or deleting (`--existing`, read-only).
    pub existing: Signal<String>,
}

impl Form {
    /// Every value, tracked.
    fn values(&self) -> [String; 5] {
        [
            self.operator.get(),
            self.preset.get().to_owned(),
            self.duration.get(),
            self.concurrency.get(),
            self.existing.get(),
        ]
    }
}

#[derive(Clone, Copy)]
pub struct Store {
    pub page: Signal<Page>,
    /// The runs selected in the sidebar, in the order picked: one shows in Profile or
    /// Operator, two or more in Compare.
    pub selection: Signal<Vec<String>>,
    /// The sidebar shows, and its width (both remembered).
    pub sidebar: Signal<bool>,
    pub sidebar_w: Signal<f32>,
    /// The keyboard's place in the sidebar's list and where a Shift-extended range starts.
    pub cursor: Signal<Option<String>>,
    pub anchor: Signal<Option<String>>,
    /// The row a context menu acts on while it is open (highlighted).
    pub context_row: Signal<Option<String>>,
    pub dialog: Signal<Option<Dialog>>,
    /// The finding the Profile is to scroll to (chosen in Find).
    pub goto_finding: Signal<Option<String>>,
    /// The Settings window of macOS is open.
    pub settings_open: Signal<bool>,
    /// A system alert (Delete, Quit) is on screen: the menus' actions wait.
    pub alert: Signal<bool>,
    /// Quitting waits for the jobs it stopped (the Quitting dialog shows it).
    pub quitting: Signal<Option<Quitting>>,
    /// A file is dragged over the window.
    pub drag_over: Signal<bool>,
    pub lang: Signal<Lang>,
    /// The language chosen in the app (`None`: the system's).
    pub lang_choice: Signal<Option<Lang>>,
    pub runs: Signal<Vec<RunRow>>,
    /// The run files opened this session from outside the store: listed with the stored runs,
    /// so a selection compares them (9.9 L3: a trace opened alone could not be).
    pub opened: Signal<Vec<RunRow>>,
    pub current: Signal<Option<Rc<ProfileModel>>>,
    /// The selection is being read: what shows stays until it has been.
    pub loading: Signal<bool>,
    /// The selection has been read for longer than [`VEIL_AFTER`]: what shows is dimmed, and
    /// the read's progress shows (Profile, Operator and Compare alike).
    pub veil: Signal<bool>,
    pub form: Form,
    pub run_state: Signal<Option<State>>,
    pub prove_state: Signal<Option<State>>,
    /// The running prove, whichever run is shown (`None` when none runs): what Stop, the
    /// toolbar, the close guard and a second prove look at. 18.1 looked at `prove_state`, the
    /// shown run's, and lost the prove when another run was selected.
    pub proving_state: Signal<Option<State>>,
    /// The Operator view's changes to the current run's operator (`PATH → VALUE`).
    pub edits: Signal<BTreeMap<String, String>>,
    pub objective: Signal<ProveObjective>,
    pub prove_budget: Signal<String>,
    pub prove_pairs: Signal<usize>,
    pub compared: Signal<Vec<Rc<ProfileModel>>>,
    pub notice: Signal<Option<(String, Tone)>>,
    /// The runs the last Delete moved to the trash, while the notice offers Undo.
    pub trashed: Signal<Option<TrashedRuns>>,
    /// The operator file a proven change was just saved to, and the run it was proved on,
    /// while the notice offers to run it (9.10 Verify).
    pub saved_offer: Signal<Option<(String, String)>>,
    /// The finding the next Prove sizes and proves (its remedy), when no value was changed.
    pub prove_finding: Signal<Option<String>>,
    /// The New Run form's plan (real targets plan before they run).
    pub plan: Signal<Option<PlanState>>,
    /// The plan of the prove asked for ([`Dialog::Prove`]), and the prove it is of.
    pub prove_plan: Signal<Option<PlanState>>,
    prove_ask: Stored<Option<(ProveRequest, crate::operator::OperatorSpec)>>,
    prove_ask_seq: Stored<u64>,
    /// The path typed on a terminal ([`Dialog::Path`]), why it did not do, and the change to
    /// save there: the run it was proved on and its values.
    pub path: Signal<String>,
    pub path_error: Signal<Option<String>>,
    save_ask: Stored<Option<(String, Vec<String>)>>,
    /// The form's values [`Store::plan`] was made for.
    plan_for: Stored<Option<[String; 5]>>,
    /// Operator files used before (newest first), and the operators the config file names.
    pub recent: Signal<Vec<String>>,
    pub configured: Signal<Vec<String>>,
    /// The operator label of the active `run_job`, frozen when the run starts.
    pub running_label: Signal<String>,
    /// The app's window (`window().id("main")`) once it opened (nsh's window model: the
    /// app root is an invisible host; its commands go to this window).
    pub window: Signal<Option<WindowRef>>,
    /// The main window's size as it was left (Linux restores it, [`WindowSize`]).
    pub window_size: Signal<Option<WindowSize>>,
    /// The sidebar's list has the keyboard focus, and its element (the focus comes back to
    /// it after a context menu, an alert or a dialog it opened).
    pub list_focused: Signal<bool>,
    pub list: Signal<Option<ElementRef>>,
    app: Stored<App>,
    data_dir: Stored<String>,
    config_file: Stored<String>,
    typed: Stored<(String, std::time::Instant)>,
    /// The app's root: work started from a view outlives the view (a page switch).
    root: Owner,
    run_job: Stored<Option<Job>>,
    prove_job: Stored<Option<Job>>,
    /// The run the running prove is of.
    prove_run_id: Signal<Option<String>>,
    /// The run whose prove just ended while something else was on screen: the notice offers to
    /// show its result.
    pub proved_offer: Signal<Option<String>>,
    /// The run store's files when [`Self::watch_store`] last looked.
    store_print: Stored<Option<u64>>,
    /// The run a verifying run (`verify_saved`) is compared with when it ends.
    verify_origin: Stored<Option<String>>,
    /// The origin of the run going (`verify_origin`, taken when it started).
    run_origin: Stored<Option<String>>,
    /// The request of the run `Run Again` repeats (`App::replaying`), behind the New Run form
    /// while the dialog is open: what the form has no field for comes from it.
    replay: Stored<Option<RunRequest>>,
    /// Since when quitting waits for the jobs it stopped, and how long it does.
    quit_since: Stored<Option<std::time::Instant>>,
    stop_grace: Stored<Duration>,
    /// Monotonic generation counter so stale async `load_run` / `compare` completions never overwrite newer selections.
    load_seq: Stored<u64>,
    /// The latest run-history read ([`Store::refresh`]).
    refresh_seq: Stored<u64>,
    /// The runs opened last, with their rows, newest first ([`Store::cached_model`]).
    models: Stored<Vec<Cached>>,
    /// Reads of a run wait while this holds `true` ([`Launch::hold_reads`]).
    hold_reads: Stored<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    /// [`Launch::hold_rows`].
    hold_rows: Stored<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    /// Notifications were asked for (once a session, when a job starts).
    asked_notifications: Stored<bool>,
    /// Jobs that ended while the window was in the background (the Dock's or taskbar's
    /// badge, cleared when the window comes back).
    unseen: Stored<u32>,
    /// The run selected last ([`Settings::last_run`]).
    last_run: Stored<Option<String>>,
    /// The list had the focus when a dialog opened: it gets it back when the dialog closes.
    focus_after_dialog: Stored<bool>,
}

/// A run opened before: its model (rows included) and its file's look when it was read.
struct Cached {
    id: String,
    print: FilePrint,
    model: Rc<data::ProfileModel>,
}

/// At most this many runs are kept opened, and at most this many rows (operations and
/// requests) in all: a 637k-operation run is about 1.3 M rows.
const CACHED_RUNS: usize = 4;

/// How long the keyboard rests on a run before it is shown ([`Store::move_cursor`]).
const SETTLE: Duration = Duration::from_millis(100);
const CACHED_ROWS: u64 = 2_000_000;

/// How long a read of the selection goes before what shows is dimmed and its progress shows:
/// a quick read changes nothing on screen but the page.
pub const VEIL_AFTER: Duration = Duration::from_millis(150);

/// The store of the running app.
pub fn store() -> Store {
    use_context::<Store>().expect("the app provides its store")
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Settings {
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    sidebar: Option<bool>,
    #[serde(default)]
    sidebar_w: Option<f32>,
    #[serde(default)]
    page: Option<String>,
    #[serde(default)]
    recent: Vec<String>,
    /// The run selected last (restored at the next start when it is still there).
    #[serde(default)]
    last_run: Option<String>,
    /// The main window's size and whether it was maximized (Linux, where the platform does
    /// not restore the window's placement).
    #[serde(default)]
    window: Option<WindowSize>,
}

/// The main window as it was left ([`Settings::window`]).
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct WindowSize {
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub maximized: bool,
}

impl Store {
    pub fn new() -> Self {
        let l = launch();
        let paths = l
            .paths
            .clone()
            .unwrap_or_else(|| crate::store::Paths::resolve(None));
        let settings: Settings = Storage::get_item(SETTINGS_KEY)
            .and_then(|j| serde_json::from_str(&j).ok())
            .unwrap_or_default();
        let choice = settings.lang.as_deref().and_then(Lang::parse);
        let page = match settings.page.as_deref() {
            Some("operator") => Page::Operator,
            _ => Page::Profile,
        };
        let app = App::new(paths.clone());
        let configured = app.configured_operators().unwrap_or_default();
        let s = Self {
            page: signal(page),
            selection: signal(Vec::new()),
            sidebar: signal(settings.sidebar.unwrap_or(true)),
            sidebar_w: signal(
                settings
                    .sidebar_w
                    .unwrap_or(SIDEBAR_W)
                    .clamp(SIDEBAR_MIN, SIDEBAR_MAX),
            ),
            cursor: signal(None),
            anchor: signal(None),
            context_row: signal(None),
            dialog: signal(None),
            goto_finding: signal(None),
            settings_open: signal(false),
            alert: signal(false),
            quitting: signal(None),
            drag_over: signal(false),
            lang: signal(choice.unwrap_or_else(i18n::system)),
            lang_choice: signal(choice),
            runs: signal(Vec::new()),
            opened: signal(Vec::new()),
            current: signal(None),
            loading: signal(false),
            veil: signal(false),
            form: Form {
                operator: signal("lab://demo".to_owned()),
                preset: signal(PRESETS[0]),
                duration: signal(String::new()),
                concurrency: signal(String::new()),
                existing: signal(String::new()),
            },
            run_state: signal(None),
            prove_state: signal(None),
            proving_state: signal(None),
            edits: signal(BTreeMap::new()),
            objective: signal(ProveObjective::Goodput),
            prove_budget: signal("5m".to_owned()),
            prove_pairs: signal(crate::config::prove_defaults::MAX_PAIRS),
            compared: signal(Vec::new()),
            notice: signal(None),
            trashed: signal(None),
            saved_offer: signal(None),
            prove_finding: signal(None),
            plan: signal(None),
            prove_plan: signal(None),
            prove_ask: stored(None),
            prove_ask_seq: stored(0),
            path: signal(String::new()),
            path_error: signal(None),
            save_ask: stored(None),
            plan_for: stored(None),
            recent: signal(settings.recent),
            configured: signal(configured),
            running_label: signal(String::new()),
            window: signal(None),
            window_size: signal(settings.window),
            list_focused: signal(false),
            list: signal(None),
            data_dir: stored(paths.data_dir.display().to_string()),
            config_file: stored(paths.config_file.display().to_string()),
            app: stored(app),
            typed: stored((String::new(), std::time::Instant::now())),
            root: Owner::current(),
            run_job: stored(None),
            prove_job: stored(None),
            prove_run_id: signal(None),
            proved_offer: signal(None),
            store_print: stored(None),
            verify_origin: stored(None),
            run_origin: stored(None),
            replay: stored(None),
            quit_since: stored(None),
            stop_grace: stored(l.stop_grace.unwrap_or(crate::app::STOP_GRACE)),
            load_seq: stored(0),
            refresh_seq: stored(0),
            models: stored(Vec::new()),
            hold_reads: stored(l.hold_reads.clone()),
            hold_rows: stored(l.hold_rows.clone()),
            asked_notifications: stored(false),
            unseen: stored(0),
            last_run: stored(settings.last_run.clone()),
            focus_after_dialog: stored(false),
        };
        s.store_print.replace(Some(s.store_print_now()));
        // Read at once: the newest run is selected from it next, and the sidebar shows it
        // on the first frame rather than the empty state.
        s.show_list(data::list(&s.app()));
        // A run to open, else the newest run is selected.
        match l.open {
            // A run file the app was opened with (`oprobe RUN.oprobe`).
            Some(p) if std::path::Path::new(&p).is_file() => s.open_file(&p),
            Some(id) => s.open_run(&id),
            // The run selected last when it is still there, else the newest.
            None => {
                let last = settings.last_run.as_deref();
                let id = s.runs.with_untracked(|r| {
                    r.iter()
                        .find(|r| Some(r.id.as_str()) == last)
                        .or_else(|| r.first())
                        .map(|r| r.id.clone())
                });
                if let Some(id) = id {
                    s.open_run(&id);
                }
            }
        }
        set_interval(Duration::from_millis(100), move || s.poll());
        // The run selected alone is the one the next start selects.
        effect(move || {
            let one = s.selection.with(|v| (v.len() == 1).then(|| v[0].clone()));
            if let Some(id) = one
                && !untracked(|| s.is_opened(&id))
                && s.last_run.with(|l| l.as_deref() != Some(id.as_str()))
            {
                s.last_run.replace(Some(id));
                untracked(|| s.persist());
            }
        });
        // The badge counts the jobs that ended unseen until the window comes back.
        effect(move || {
            if s.window_focused() && untracked(|| s.unseen.with(|n| *n > 0)) {
                s.unseen.replace(0);
                if !crate::ui::kit::in_terminal() {
                    set_badge(0);
                }
            }
        });
        // The focus comes back to the list after a dialog it opened closes.
        effect(move || {
            let open = s.dialog.with(|d| d.is_some());
            untracked(|| {
                if open {
                    if !s.focus_after_dialog.with(|f| *f) {
                        s.focus_after_dialog.replace(s.list_focused.get_untracked());
                    }
                } else if s.focus_after_dialog.with(|f| *f) {
                    s.focus_after_dialog.replace(false);
                    s.focus_list();
                }
            });
        });
        // The store is watched: runs the CLI makes (or removes) show without a restart
        // (9.x defect 4).
        set_interval(Duration::from_secs(1), move || s.watch_store());
        // What is remembered follows the signals; the width is saved once a drag ends.
        effect(move || {
            let _ = (
                s.sidebar.get(),
                s.page.get(),
                s.recent.get(),
                s.lang_choice.get(),
            );
            untracked(|| s.persist());
        });
        // A change of the form drops its plan: it no longer says what Run does.
        // Compared with the form it was made for: this effect may run after a plan of the values
        // just set was asked for (nsh 0.10.1), and is not to drop that one.
        effect(move || {
            let now = s.form.values();
            untracked(|| {
                if s.plan_for.with(|p| p.as_ref() != Some(&now)) {
                    s.plan.set(None);
                }
            });
        });
        // A run to repeat belongs to the New Run dialog it opened: closing the dialog (Cancel,
        // or the run starting) lets it go.
        effect(move || {
            if s.dialog.get() != Some(Dialog::NewRun) {
                s.replay.replace(None);
                // A New Run closed without running: the run it was for is gone with it.
                s.verify_origin.replace(None);
            }
        });
        s
    }

    /// Save the settings (the language, the sidebar and its width, the page, recent files).
    pub fn persist(&self) {
        let settings = Settings {
            lang: self
                .lang_choice
                .get_untracked()
                .map(|l| l.code().to_owned()),
            sidebar: Some(self.sidebar.get_untracked()),
            sidebar_w: Some(self.sidebar_w.get_untracked()),
            page: Some(
                match self.page.get_untracked() {
                    Page::Profile => "profile",
                    Page::Operator => "operator",
                }
                .to_owned(),
            ),
            recent: self.recent.get_untracked(),
            last_run: self.last_run.with(|l| l.clone()),
            window: self.window_size.get_untracked(),
        };
        if let Ok(j) = serde_json::to_string(&settings) {
            let _ = Storage::set_item(SETTINGS_KEY, j);
        }
    }

    /// Run `f` under the app's root (it outlives the view that started it).
    pub fn task(&self, f: impl std::future::Future<Output = ()> + 'static) {
        self.root.run(|| {
            spawn(f);
        });
    }

    /// The config file's path.
    pub fn config_file(&self) -> String {
        self.config_file.with(|d| d.clone())
    }

    /// A dialog of the main window or a system alert is open: the menus' actions wait (the
    /// Settings window of macOS is not modal, so it does not count).
    pub fn modal(&self) -> bool {
        self.alert.get() || self.dialog.with(|d| d.is_some())
    }

    /// Open Settings: its window on macOS, the preferences dialog elsewhere.
    pub fn open_settings(&self) {
        if crate::ui::menus::settings_window() {
            self.settings_open.set(true);
        } else {
            self.dialog.set(Some(Dialog::Settings));
        }
    }

    /// The operators of the form are all `lab://` scenarios (nothing to plan: the lab is
    /// local and its data goes with it).
    pub fn form_is_lab(&self) -> bool {
        let ops = split_operators(&self.form.operator.get());
        !ops.is_empty() && ops.iter().all(|o| o.starts_with("lab://"))
    }

    /// Where runs are stored.
    pub fn data_dir(&self) -> String {
        self.data_dir.with(|d| d.clone())
    }

    pub fn app(&self) -> App {
        self.app.with(|a| a.clone())
    }

    /// The `.oprobe` file of stored run `id`.
    pub fn run_file(&self, id: &str) -> std::path::PathBuf {
        self.app().store().run_path(id)
    }

    /// Reload the run history when the run store changed on disk (another process ran or
    /// removed runs): its files' names and modification times, compared to the last look.
    fn watch_store(&self) {
        let print = self.store_print_now();
        let before = self.store_print.with(|p| *p);
        self.store_print.replace(Some(print));
        if before != Some(print) {
            self.refresh();
        }
    }

    /// The run store's fingerprint: its stored files' names and modification times. The first
    /// is taken before the first listing, so a run stored between the two is listed on the
    /// next tick rather than taken into the fingerprint unseen.
    fn store_print_now(&self) -> u64 {
        let dir = self.app().store().run_path("x");
        let mut seen: Vec<(String, std::time::SystemTime)> = dir
            .parent()
            .and_then(|dir| std::fs::read_dir(dir).ok())
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        // Runs being written are `.tmp`: they show once stored.
                        (name.ends_with(".json") || name.ends_with(".oprobe")).then_some(())?;
                        Some((name, e.metadata().ok()?.modified().ok()?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        seen.sort();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&seen, &mut h);
        std::hash::Hasher::finish(&h)
    }

    /// Reload the run history.
    /// The run history is read off the UI thread (every sidecar and prove of the store); a
    /// newer refresh drops what an older one read.
    pub fn refresh(&self) {
        let seq = self.refresh_seq.with(|g| g.wrapping_add(1));
        self.refresh_seq.replace(seq);
        let (app, s) = (self.app(), *self);
        self.root.run(|| {
            spawn(async move {
                let res = jobs::off_thread(move || data::list(&app)).await;
                if s.refresh_seq.with(|g| *g) == seq
                    && let Some(res) = res
                {
                    s.show_list(res);
                }
            })
        });
    }

    fn show_list(&self, res: anyhow::Result<Vec<RunRow>>) {
        match res {
            Ok(mut runs) => {
                runs.extend(self.opened.get_untracked());
                // No run left: the empty state's "Profile the lab…" opens on the lab again,
                // not on the operator of a run since deleted (9.11 B4).
                if runs.is_empty() && !self.running() {
                    self.form.operator.set("lab://demo".to_owned());
                }
                // An unchanged list leaves the sidebar as it is: it rebuilds a row per run.
                if self.runs.with_untracked(|r| *r != runs) {
                    let listed =
                        |id: &str| self.runs.with_untracked(|r| r.iter().any(|x| x.id == id));
                    // Removed by another process (`oprobe show --rm`): its page closes, with its
                    // buttons, and says so.
                    let gone: Vec<String> = self
                        .selection
                        .get_untracked()
                        .into_iter()
                        .filter(|id| {
                            listed(id)
                                && !runs.iter().any(|x| x.id == *id)
                                && !self.run_file(id).exists()
                        })
                        .collect();
                    self.runs.set(runs);
                    if !gone.is_empty() {
                        let left: Vec<String> = self
                            .selection
                            .get_untracked()
                            .into_iter()
                            .filter(|id| !gone.contains(id))
                            .collect();
                        if left.is_empty() {
                            self.selection.set(Vec::new());
                            self.current.set(None);
                        } else {
                            self.show_selection(left);
                        }
                        self.say(i18n::trf("runs.gone", &[&gone.join(", ")]), Tone::Neutral);
                    }
                }
            }
            Err(e) => self.say(format!("{e:#}"), Tone::Crit),
        }
    }

    /// Show `msg` in the notice bar (and read it to screen readers). A notice offering Undo
    /// gives way: its runs stay in the trash.
    pub fn say(&self, msg: impl Into<String>, tone: Tone) {
        let msg = msg.into();
        self.let_trash_go();
        self.saved_offer.set(None);
        self.proved_offer.set(None);
        announce_for_accessibility(msg.clone());
        self.notice.set(Some((msg, tone)));
    }

    /// Dismiss the notice bar.
    pub fn dismiss(&self) {
        self.let_trash_go();
        self.saved_offer.set(None);
        self.proved_offer.set(None);
        self.notice.set(None);
    }

    // ---------------------------------------------------------------------------------
    // Settings
    // ---------------------------------------------------------------------------------

    /// Choose the app's language (`None`: follow the system); remembered.
    pub fn set_lang(&self, choice: Option<Lang>) {
        let resolved = choice.unwrap_or_else(i18n::system);
        // Set `GLOBAL` before `batch` flushes synchronous effects (such as `menus::install`),
        // so native menus rebuild immediately in the new language.
        i18n::set_global(resolved);
        batch(|| {
            self.lang_choice.set(choice);
            self.lang.set(resolved);
        });
    }

    // ---------------------------------------------------------------------------------
    // Runs
    // ---------------------------------------------------------------------------------

    pub fn running(&self) -> bool {
        self.run_state
            .with(|s| s.as_ref().is_some_and(|s| s.outcome.is_none()))
    }

    pub fn proving(&self) -> bool {
        self.proving_state.with(|s| s.is_some())
    }

    /// The form's fields as the service layer takes them (the key of a message for the notice
    /// bar when a field does not read).
    fn form_fields(&self) -> Result<RunForm, &'static str> {
        let f = self.form;
        let operators = split_operators(&f.operator.get());
        if operators.is_empty() {
            return Err("runs.need_operator");
        }
        let nonempty =
            |s: Signal<String>| Some(s.get().trim().to_owned()).filter(|v| !v.is_empty());
        let concurrency = match nonempty(f.concurrency).map(|c| c.parse::<usize>()) {
            Some(Ok(n)) if n > 0 => Some(n),
            Some(_) => return Err("runs.bad_concurrency"),
            None => None,
        };
        Ok(RunForm {
            operators,
            preset: Some(f.preset.get().to_owned()),
            duration: nonempty(f.duration),
            concurrency,
            existing: nonempty(f.existing),
        })
    }

    /// The run request the form sends (`RunForm::request`: the fields over the run being
    /// repeated, if one is).
    fn form_request(&self) -> Result<RunRequest, &'static str> {
        let form = untracked(|| self.form_fields())?;
        Ok(self.replay.with(|r| form.request(r.as_ref())))
    }

    /// While the form repeats a run: the command of the request it sends now (the rate, the
    /// dataset, the seed and the operator's values have no field: the command names them).
    pub fn replayed_command(&self) -> Option<String> {
        let form = self.form_fields().ok()?;
        self.replay
            .with(|r| r.as_ref().and_then(|r| form.repeat_command(r)))
    }

    /// Plan the form's run (`App::plan`): what it writes, reads and deletes, its budgets.
    pub fn plan_run(&self) {
        let req = match self.form_request() {
            Ok(r) => r,
            Err(key) => {
                self.plan
                    .set(Some(PlanState::Failed(i18n::tr(key).to_owned())));
                return;
            }
        };
        let (app, s) = (self.app(), *self);
        let asked = untracked(|| self.form.values());
        self.plan_for.replace(Some(asked.clone()));
        self.plan.set(Some(PlanState::Planning));
        self.root.run(|| {
            spawn(async move {
                let res = jobs::off_thread(move || {
                    app.plan(&req)
                        .map(|p| data::plan_view(&p))
                        .map_err(|e| format!("{e:#}"))
                })
                .await;
                // A change of the form meanwhile dropped what this plan was for, also when a
                // newer plan is under way (18.1 showed the older form's plan then).
                if s.plan.get_untracked() != Some(PlanState::Planning)
                    || s.plan_for.with(|p| p.as_ref() != Some(&asked))
                {
                    return;
                }
                s.plan.set(Some(match res {
                    Some(Ok(p)) => PlanState::Ready(Rc::new(p)),
                    Some(Err(e)) => PlanState::Failed(e),
                    None => PlanState::Failed(i18n::tr("app.failed").to_owned()),
                }));
            })
        });
    }

    /// The New Run dialog's default action: a lab run starts; a real target plans first, then
    /// runs once its plan shows.
    pub fn submit_new_run(&self) {
        if untracked(|| self.form_is_lab())
            || matches!(self.plan.get_untracked(), Some(PlanState::Ready(_)))
        {
            self.start_run();
        } else if self.plan.get_untracked() != Some(PlanState::Planning) {
            self.plan_run();
        }
    }

    /// Start a run of the form's operators (`App::run`).
    pub fn start_run(&self) {
        if self.running() {
            return;
        }
        let req = match self.form_request() {
            Ok(r) => r,
            Err(key) => {
                self.say(i18n::tr(key), Tone::Warn);
                return;
            }
        };
        let files: Vec<String> = req
            .operators
            .iter()
            .filter(|o| o.ends_with(".toml"))
            .cloned()
            .collect();
        if !files.is_empty() {
            self.recent.update(|r| {
                for f in files.iter().rev() {
                    r.retain(|x| x != f);
                    r.insert(0, f.clone());
                }
                r.truncate(RECENT_MAX);
            });
        }
        let label = req.operators.join(" ");
        // The run this one opens beside when it ends (Verify, Reproduce), if any.
        let origin = self.verify_origin.with(|o| o.clone());
        self.run_origin.replace(origin);
        self.verify_origin.replace(None);
        let job = Job::run(self.app(), req);
        jobs::track(&job);
        self.ask_notifications();
        self.dismiss();
        self.dialog.set(None);
        self.plan.set(None);
        self.running_label.set(label);
        self.run_state.set(Some(job.peek()));
        self.run_job.replace(Some(job));
    }

    pub fn stop_run(&self) {
        if let Some(j) = self.run_job.with(|j| j.clone()) {
            j.stop();
        }
    }

    /// Select stored run `id` alone and show it.
    pub fn open_run(&self, id: &str) {
        batch(|| {
            self.selection.set(vec![id.to_owned()]);
            self.cursor.set(Some(id.to_owned()));
            self.anchor.set(Some(id.to_owned()));
        });
        self.load_run(id);
    }

    /// New Run on the operator `target` (a storage URL), planned first, as an `op.toml` opens.
    fn open_target(&self, target: String) {
        self.form.operator.set(target);
        self.dialog.set(Some(Dialog::NewRun));
        self.plan_run();
    }

    /// Open a file (`.oprobe` run/trace, `.prove.json` prove result, or `op.toml` operator).
    pub fn open_file(&self, path: &str) {
        let p = std::path::Path::new(path);
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if ext == "toml" {
            self.form.operator.set(quote_operator_arg(path));
            self.dialog.set(Some(Dialog::NewRun));
            if !untracked(|| self.form_is_lab()) {
                self.plan_run();
            }
            return;
        }
        if path.ends_with(".prove.json") || ext == "json" {
            self.open_prove_file(path);
            return;
        }
        self.open_run_file(path);
    }

    /// Open a `.prove.json` (or a `.json` that may be one) off the UI thread: the file is
    /// read and parsed once, and the tails read only its trials' reports (11.1 U1: twice, and
    /// every trial's whole run file, froze the app). A `.json` that is no prove opens as a run.
    fn open_prove_file(&self, path: &str) {
        let seq = self.next_load_seq();
        self.begin_loading(seq);
        let (app, s, path) = (self.app(), *self, path.to_owned());
        let held = self.reads_held();
        self.root.run(|| {
            spawn(async move {
                let named = path.ends_with(".prove.json");
                let res = jobs::off_thread({
                    let path = path.clone();
                    move || {
                        held();
                        data::opened_prove(&app, &path, named)
                    }
                })
                .await;
                if s.load_seq.with(|g| *g) != seq {
                    return;
                }
                s.end_loading();
                match res {
                    Some(Ok(Some(opened))) => s.show_opened_prove(opened),
                    Some(Ok(None)) => s.open_run_file(&path),
                    Some(Err(e)) => s.say(e, Tone::Crit),
                    None => s.say(i18n::tr("app.failed"), Tone::Crit),
                }
            })
        });
    }

    /// Show a prove read by [`data::opened_prove`]: over its run when the run is stored, else over
    /// the run core makes of the prove.
    fn show_opened_prove(&self, o: data::OpenedProve) {
        let data::OpenedProve {
            run_id,
            proved,
            standalone,
        } = o;
        self.page.set(Page::Operator);
        match standalone {
            None => {
                batch(|| {
                    self.selection.set(vec![run_id.clone()]);
                    self.cursor.set(Some(run_id.clone()));
                    self.anchor.set(Some(run_id.clone()));
                });
                self.load_run_with(&run_id, Some(proved));
            }
            Some(standalone) => {
                batch(|| {
                    self.selection.set(Vec::new());
                    self.compared.set(Vec::new());
                    self.current.set(Some(Rc::new(standalone)));
                    self.edits.set(BTreeMap::new());
                    self.prove_finding.set(None);
                    self.prove_state.set(Some(State {
                        outcome: Some(Outcome::Proved(Box::new(proved))),
                        ..Default::default()
                    }));
                });
            }
        }
    }

    /// Open a run file (`.oprobe` or a report `.json`) from outside the store.
    fn open_run_file(&self, path: &str) {
        // Listed beside the stored runs and selected, so a ⌘-click compares it with them.
        let listed = self.list_opened(path);
        self.selection.set(if listed {
            vec![path.to_owned()]
        } else {
            Vec::new()
        });
        self.load_run(path);
    }

    /// Whether sidebar row `id` is a file opened from outside the store (its id is its path).
    pub fn is_opened(&self, id: &str) -> bool {
        self.opened.with_untracked(|o| o.iter().any(|r| r.id == id))
    }

    /// List run file `path`, opened from outside the store, in the sidebar (9.9 L3); whether
    /// it is listed under its path.
    fn list_opened(&self, path: &str) -> bool {
        let Some(row) = data::opened_row(&self.app(), path) else {
            return false;
        };
        let known = self
            .opened
            .with_untracked(|o| o.iter().any(|r| r.id == row.id));
        if !known {
            self.opened.update(|o| o.push(row));
            self.refresh();
        }
        true
    }

    /// Open one or more files: several `.oprobe` / report `.json` files open side by side in
    /// Compare.
    pub fn open_files(&self, paths: &[std::path::PathBuf]) {
        if paths.is_empty() {
            return;
        }
        if paths.len() == 1 {
            self.open_file(&paths[0].to_string_lossy());
            return;
        }
        let run_files: Vec<String> = paths
            .iter()
            .filter(|p| {
                let s = p.to_string_lossy();
                !s.ends_with(".toml") && !s.ends_with(".prove.json")
            })
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        if run_files.len() >= 2 {
            for f in &run_files {
                self.list_opened(f);
            }
            self.show_selection(run_files);
        } else if let Some(first) = paths.first() {
            self.open_file(&first.to_string_lossy());
        }
    }

    /// The runs in the sidebar's order: grouped under their operator, the group of the newest
    /// run first.
    pub fn ordered(&self) -> Vec<RunRow> {
        self.runs.with(|r| data::sidebar_order(r))
    }

    /// Change the selection as a press on run `id` with `how` does, then show it: one run in
    /// Profile or Operator, two or more in Compare.
    pub fn select(&self, id: &str, how: Select) {
        self.select_with(id, how, false);
    }

    /// [`Self::select`]; `settle`: from the keyboard, shown once it rests.
    fn select_with(&self, id: &str, how: Select, settle: bool) {
        let before = self.selection.get_untracked();
        let ids: Vec<String> = untracked(|| self.ordered())
            .into_iter()
            .map(|r| r.id)
            .collect();
        let anchor = self
            .anchor
            .get_untracked()
            .or_else(|| before.last().cloned());
        let next = match how {
            Select::Only => vec![id.to_owned()],
            Select::Toggle => {
                let mut v = before.clone();
                if let Some(i) = v.iter().position(|x| x == id) {
                    v.remove(i);
                } else {
                    v.push(id.to_owned());
                }
                v
            }
            Select::Extend => {
                let a = anchor
                    .as_ref()
                    .and_then(|a| ids.iter().position(|x| x == a));
                match (a, ids.iter().position(|x| x == id)) {
                    (Some(a), Some(b)) if a <= b => ids[a..=b].to_vec(),
                    // Upwards: the anchor stays the run shown first.
                    (Some(a), Some(b)) => ids[b..=a].iter().rev().cloned().collect(),
                    _ => vec![id.to_owned()],
                }
            }
        };
        batch(|| {
            self.cursor.set(Some(id.to_owned()));
            if how != Select::Extend {
                self.anchor.set(Some(id.to_owned()));
            }
        });
        if next == before {
            return;
        }
        if settle {
            self.show_selection_settled(next);
        } else {
            self.show_selection(next);
        }
    }

    /// Select `ids` at once, and show them once the keyboard has rested for [`SETTLE`]: a key
    /// held down walks the list without reading every run it passes.
    fn show_selection_settled(&self, ids: Vec<String>) {
        self.selection.set(ids.clone());
        // Drops what is loading for the selection before (its result is no longer wanted).
        let seq = self.next_load_seq();
        let s = *self;
        self.root.run(|| {
            set_timeout(SETTLE, move || {
                if s.load_seq.with(|g| *g) == seq {
                    s.show_selection(ids);
                }
            });
        });
    }

    /// Move the keyboard's place in the sidebar (`extend`: Shift held, the range from the
    /// anchor grows or shrinks), selecting and showing what it reaches.
    pub fn move_cursor(&self, to: Move, extend: bool) {
        let ids: Vec<String> = untracked(|| self.ordered())
            .into_iter()
            .map(|r| r.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let at = self
            .cursor
            .get_untracked()
            .and_then(|c| ids.iter().position(|x| *x == c));
        let last = ids.len() - 1;
        let i = match (to, at) {
            (Move::First, _) => 0,
            (Move::Last, _) => last,
            (Move::Prev, Some(i)) => i.saturating_sub(1),
            (Move::Next, Some(i)) => (i + 1).min(last),
            (Move::Prev, None) => last,
            (Move::Next, None) => 0,
        };
        let how = if extend { Select::Extend } else { Select::Only };
        self.select_with(&ids[i].clone(), how, true);
    }

    /// Type-select: the next run (after the keyboard's place) whose short id, operator or
    /// workload starts with what was typed in the last second.
    pub fn type_select(&self, c: char) {
        let now = std::time::Instant::now();
        let typed = self.typed.with(|(t, at)| {
            if now.duration_since(*at) > Duration::from_secs(1) {
                c.to_string()
            } else {
                format!("{t}{c}")
            }
        });
        self.typed.replace((typed.clone(), now));
        let rows = untracked(|| self.ordered());
        let start = self
            .cursor
            .get_untracked()
            .and_then(|c| rows.iter().position(|r| r.id == c))
            // A longer prefix may still match where the place is; one letter moves on.
            .map(|i| if typed.chars().count() > 1 { i } else { i + 1 })
            .unwrap_or(0);
        let n = rows.len();
        let hit = (0..n).map(|k| &rows[(start + k) % n.max(1)]).find(|r| {
            let short = r.id.rsplit('-').next().unwrap_or(&r.id);
            let after_scheme = r
                .operator
                .split_once("://")
                .map(|(_, rest)| rest)
                .unwrap_or("");
            [short, r.operator.as_str(), after_scheme, r.preset.as_str()]
                .iter()
                .filter(|t| !t.is_empty())
                .any(|t| t.to_lowercase().starts_with(&typed))
        });
        if let Some(r) = hit {
            self.select_with(&r.id.clone(), Select::Only, true);
        }
    }

    /// The selection starts being read (read `seq`): after [`VEIL_AFTER`] still reading it,
    /// the page is veiled.
    fn begin_loading(&self, seq: u64) {
        self.loading.set(true);
        let s = *self;
        self.root.run(|| {
            set_timeout(VEIL_AFTER, move || {
                if s.load_seq.with(|g| *g) == seq && s.loading.get_untracked() {
                    s.veil.set(true);
                }
            });
        });
    }

    /// The selection has been read (or is no longer being read).
    fn end_loading(&self) {
        batch(|| {
            self.loading.set(false);
            self.veil.set(false);
        });
    }

    /// The reads of a run, off the UI thread: what waits while [`Launch::hold_reads`] holds.
    fn reads_held(&self) -> impl Fn() + Send + Clone + 'static {
        Self::held(self.hold_reads.with(|h| h.clone()))
    }

    fn held(
        hold: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> impl Fn() + Send + Clone + 'static {
        move || {
            while hold
                .as_ref()
                .is_some_and(|h| h.load(std::sync::atomic::Ordering::Relaxed))
            {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    fn next_load_seq(&self) -> u64 {
        let next = self.load_seq.with(|g| g.wrapping_add(1));
        self.load_seq.replace(next);
        next
    }

    /// Select every run of `ids` and show them.
    pub fn show_selection(&self, ids: Vec<String>) {
        self.selection.set(ids.clone());
        match ids.len() {
            0 => {
                let _ = self.next_load_seq();
                self.end_loading();
                self.current.set(None);
                self.compared.set(Vec::new());
            }
            1 => {
                self.compared.set(Vec::new());
                self.load_run(&ids[0]);
            }
            _ => {
                self.current.set(None);
                self.compare(ids);
            }
        }
    }

    /// Load stored run `id` (or a run file) as the current run.
    fn load_run(&self, id: &str) {
        self.load_run_with(id, None);
    }

    fn load_run_with(&self, id: &str, preferred_prove: Option<jobs::Proved>) {
        let seq = self.next_load_seq();
        let (app, id, s) = (self.app(), id.to_owned(), *self);
        let held = self.reads_held();
        self.begin_loading(seq);
        // Opened before and unchanged on disk: its rows are not read again, only what changes
        // of a stored run (its proves and case).
        if let Some(model) = self.cached_model(&id) {
            self.root.run(|| {
                spawn(async move {
                    let run_id = model.id.clone();
                    let fresh = jobs::off_thread(move || {
                        held();
                        data::proves_and_case(&app, &id, &run_id)
                    })
                    .await;
                    if s.load_seq.with(|g| *g) != seq {
                        return;
                    }
                    let mut m = (*model).clone();
                    if let Some((proves, case)) = fresh {
                        if let Some(proves) = proves {
                            m.proves = proves;
                        }
                        m.case = case;
                    }
                    s.end_loading();
                    s.show_run(m, preferred_prove);
                })
            });
            return;
        }
        self.root.run(|| {
            spawn(async move {
                // The report first: it paints at once, and the rows fill in behind.
                let first = jobs::off_thread({
                    let (app, id) = (app.clone(), id.clone());
                    move || {
                        held();
                        data::profile_report(&app, &id)
                    }
                })
                .await;
                if s.load_seq.with(|g| *g) != seq {
                    return;
                }
                let painted = matches!(first, Some(Ok(_)));
                // Painted from its report: the run shows, and its rows fill in behind.
                if let Some(Ok(m)) = first {
                    s.end_loading();
                    s.show_run(m, preferred_prove.clone());
                }
                // Its file's look before its rows are read: a run rewritten meanwhile is not
                // kept under the old look.
                let print = file_print(&s.run_file(&id));
                let read_case = !painted || s.current.with_untracked(|c| c.is_none());
                let rows_held = Self::held(s.hold_rows.with(|h| h.clone()));
                let res = jobs::off_thread({
                    let id = id.clone();
                    move || {
                        rows_held();
                        // The proves and case the report's model read already.
                        let mut m = data::profile_rows(&app, &id)?;
                        if read_case {
                            let (proves, case) = data::proves_and_case(&app, &id, &m.id);
                            m.proves = proves.unwrap_or_default();
                            m.case = case;
                        }
                        anyhow::Ok(m)
                    }
                })
                .await
                .map(|r| r.map_err(|e| format!("{e:#}")));
                if s.load_seq.with(|g| *g) != seq {
                    return;
                }
                s.end_loading();
                if let (Some(Ok(m)), Some(print)) = (&res, print) {
                    s.keep_model(&id, print, m);
                }
                match res {
                    // The rows of the run already shown: the same choices, now with its rows.
                    Some(Ok(mut m)) if !read_case => {
                        // As they are now: a change saved, or a prove done, while the rows
                        // were read (18.1 went back to what they had been before).
                        s.current.with_untracked(|c| {
                            if let Some(c) = c.as_ref().filter(|c| c.id == m.id) {
                                m.proves = c.proves.clone();
                                m.case = c.case.clone();
                            }
                        });
                        s.current.set(Some(Rc::new(m)));
                    }
                    Some(Ok(m)) => s.show_run(m, preferred_prove),
                    // The run shown before is not the one selected now: its page would read as
                    // the unreadable run's.
                    res => {
                        if !painted {
                            s.current.set(None);
                        }
                        s.say(
                            match res {
                                Some(Err(e)) => e,
                                _ => i18n::tr("app.failed").to_owned(),
                            },
                            Tone::Crit,
                        )
                    }
                }
            })
        });
    }

    /// The model of run `id` as it was last opened, when its file has not changed since.
    fn cached_model(&self, id: &str) -> Option<Rc<data::ProfileModel>> {
        let print = file_print(&self.run_file(id))?;
        self.models.with(|c| {
            c.iter()
                .find(|c| c.id == id && c.print == print)
                .map(|c| c.model.clone())
        })
    }

    /// Keep the model of run `id` (its file's look `print`) for the next time it is opened,
    /// newest first, dropping the oldest beyond [`CACHED_RUNS`] runs or [`CACHED_ROWS`] rows.
    fn keep_model(&self, id: &str, print: FilePrint, m: &data::ProfileModel) {
        let mut c = self.models.with(|c| {
            c.iter()
                .filter(|c| c.id != id)
                .map(|c| Cached {
                    id: c.id.clone(),
                    print: c.print,
                    model: c.model.clone(),
                })
                .collect::<Vec<_>>()
        });
        c.insert(
            0,
            Cached {
                id: id.to_owned(),
                print,
                model: Rc::new(m.clone()),
            },
        );
        let mut rows = 0;
        c.retain(|c| {
            rows += c.model.ops_count + c.model.requests_count;
            rows <= CACHED_ROWS
        });
        c.truncate(CACHED_RUNS);
        self.models.replace(c);
    }

    /// Show the model of a newly selected run, with the prove and objective it starts with.
    fn show_run(self, mut m: data::ProfileModel, preferred_prove: Option<jobs::Proved>) {
        let s = self;
        batch(|| {
            if let Some(ref p) = preferred_prove
                && !m.proves.iter().any(|x| x.prove_id == p.prove_id)
            {
                m.proves.insert(0, p.clone());
            }
            let active_prove = s
                .prove_job
                .with(|j| j.clone())
                .filter(|_| {
                    s.prove_run_id
                        .with_untracked(|rid| rid.as_deref() == Some(m.id.as_str()))
                })
                .map(|j| j.peek());
            let chosen_prove = preferred_prove
                .or_else(|| m.proves.first().cloned())
                .map(|p| State {
                    outcome: Some(Outcome::Proved(Box::new(p))),
                    ..Default::default()
                });
            // The objective follows the run's top finding, as `show`'s `next` does
            // (9.10 B6: it kept the last prove's), unless a prove of it is running.
            if !s
                .prove_run_id
                .with_untracked(|r| r.as_deref() == Some(m.id.as_str()))
            {
                s.objective.set(
                    (m.rows.0.report.findings.first())
                        .map(|f| ProveObjective::of(&m.rows.0.report, &f.code))
                        .unwrap_or_default(),
                );
            }
            s.current.set(Some(Rc::new(m)));
            s.edits.set(BTreeMap::new());
            s.prove_finding.set(None);
            s.prove_state.set(active_prove.or(chosen_prove));
        });
    }

    /// Give the keyboard focus to the sidebar's list (after a menu, an alert or a dialog it
    /// opened).
    pub fn focus_list(&self) {
        if let Some(l) = self.list.get_untracked() {
            l.focus();
        }
    }

    /// Ask for notifications, once a session, as a job starts (the user did something that
    /// ends later): macOS shows none until the app has asked.
    fn ask_notifications(&self) {
        if crate::ui::kit::in_terminal() || self.asked_notifications.with(|a| *a) {
            return;
        }
        self.asked_notifications.replace(true);
        let answer = request_notification_permission();
        self.task(async move {
            let _ = answer.await;
        });
    }

    /// Open what a pressed notification is about (its id: `run:ID`, `runs:ID ID…` or
    /// `prove:ID`), for as long as the app runs.
    pub fn follow_notification_presses(&self) {
        let s = *self;
        self.root.run(|| {
            spawn(async move {
                loop {
                    let id = next_notification_press().await.id;
                    s.focus_window();
                    if let Some(run) = id.strip_prefix("run:") {
                        s.open_run(run);
                    } else if let Some(runs) = id.strip_prefix("runs:") {
                        s.show_selection(runs.split(' ').map(str::to_owned).collect());
                    } else if let Some(run) = id.strip_prefix("prove:") {
                        s.show_proof(run);
                    }
                }
            })
        });
    }

    /// Show the prove of run `id` (under way or ended): its Operator page.
    pub fn show_proof(&self, id: &str) {
        self.page.set(Page::Operator);
        if self
            .current
            .with_untracked(|c| c.as_ref().is_some_and(|m| m.id == id))
        {
            self.dismiss();
        } else {
            self.open_run(id);
        }
    }

    /// Bring the app's window to the front and focus it (a reopen, files opened with it).
    pub fn focus_window(&self) {
        if let Some(w) = self.window.get_untracked() {
            w.focus();
        }
    }

    /// Whether the app's window has the keyboard focus (true before it reports a state, and
    /// on a terminal).
    pub fn window_focused(&self) -> bool {
        self.window
            .get()
            .and_then(|w| w.state())
            .is_none_or(|st| st.focused)
    }

    /// Put `text` on the clipboard; "Copied" once the system says it took it, a warning when
    /// it refused (a platform that does not say leaves the notice as it is).
    pub fn copy(&self, text: String) {
        let answer = set_clipboard_text(text);
        let s = *self;
        self.root.run(|| {
            spawn(async move {
                match answer.await {
                    ClipboardWrite::Written => s.say(i18n::tr("app.copied"), Tone::Ok),
                    ClipboardWrite::Failed => s.say(i18n::tr("app.copy_failed"), Tone::Warn),
                    _ => {}
                }
            })
        });
    }

    /// Run the operator file a proven change was saved to with the workload of the run it was
    /// proved on (`App::verifying`); when it ends, the two runs open side by side (9.10).
    pub fn verify_saved(&self) {
        let Some(cur) = self.current.get_untracked() else {
            return;
        };
        // The notice's offer, else the case's saved operator: Verify stays offered for as long
        // as the case is saved (9.x defect 2: a later notice took the offer away).
        let saved = self
            .saved_offer
            .get_untracked()
            .filter(|(_, origin)| *origin == cur.id)
            .map(|(file, _)| file)
            .or_else(|| self.saved_operator_of(&cur));
        let Some(file) = saved else {
            return;
        };
        let origin = cur.id.clone();
        let f = self.form;
        let request = self.app().verifying(&cur.rows.0.report.spec, &file);
        let shown = RunForm::of(&request);
        batch(|| {
            f.operator.set(quote_operator_arg(&file));
            if let Some(p) = PRESETS
                .iter()
                .find(|p| Some(**p) == shown.preset.as_deref())
            {
                f.preset.set(p);
            }
            f.duration.set(shown.duration.unwrap_or_default());
            f.concurrency
                .set(shown.concurrency.map(|c| c.to_string()).unwrap_or_default());
            f.existing.set(shown.existing.unwrap_or_default());
        });
        self.replay.replace(Some(request));
        self.verify_origin.replace(Some(origin));
        if untracked(|| self.form_is_lab()) {
            self.start_run();
            self.replay.replace(None);
        } else {
            self.dialog.set(Some(Dialog::NewRun));
            self.plan_run();
        }
    }

    /// The OPERATOR argument of the operator the case of run `m` saved its change to.
    pub fn saved_operator_of(&self, m: &data::ProfileModel) -> Option<String> {
        m.case.as_ref()?.record.saved.as_ref()?.operator_ref.clone()
    }

    /// Record a save on the case of run `id` (`App::record_saved`), and show it.
    fn record_saved(&self, id: &str, saved: &crate::app::SavedOperator) {
        let app = self.app();
        if let Err(e) = app.record_saved(id, saved) {
            self.say(format!("{e:#}"), Tone::Warn);
            return;
        }
        let case = app.case(&RunRef::from(id)).ok().flatten();
        self.current.update(|cur| {
            if let Some(m) = cur
                && m.id == id
            {
                let mut next = (**m).clone();
                next.case = case;
                *cur = Some(Rc::new(next));
            }
        });
        self.refresh();
    }

    /// Run the selected run again, as it ran: its operator and its whole workload
    /// (`App::replaying` of its spec). Local `lab://` targets start at once; real
    /// storage targets open New Run with their plan so writes are reviewed first. A production
    /// trace has no workload to repeat: New Run opens on one like it
    /// (`reproduce`).
    pub fn run_again(&self) {
        self.verify_origin.replace(None);
        let Some(cur) = self.current.get_untracked() else {
            return;
        };
        let f = self.form;
        let report = &cur.rows.0.report;
        if report.is_trace() {
            self.reproduce();
            return;
        }
        let request = self.app().replaying(&report.spec);
        let shown = RunForm::of(&request);
        batch(|| {
            f.operator.set(
                shown
                    .operators
                    .iter()
                    .map(|o| quote_operator_arg(o))
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            if let Some(p) = PRESETS
                .iter()
                .find(|p| Some(**p) == shown.preset.as_deref())
            {
                f.preset.set(p);
            }
            f.duration.set(shown.duration.unwrap_or_default());
            f.concurrency
                .set(shown.concurrency.map(|c| c.to_string()).unwrap_or_default());
            f.existing.set(shown.existing.unwrap_or_default());
        });
        self.replay.replace(Some(request));
        if untracked(|| self.form_is_lab()) {
            self.start_run();
            self.replay.replace(None);
        } else {
            self.dialog.set(Some(Dialog::NewRun));
            self.plan_run();
        }
    }

    /// Reproduce the workload of the selected production trace (9.9 L2): New Run opens on the
    /// workload `App::reproducing` names (its mix, range sizes, hot keys, concurrency), with
    /// the operator left to the user: the run writes, and what was traced is production.
    pub fn reproduce(&self) {
        let Some(cur) = self.current.get_untracked() else {
            return;
        };
        let f = self.form;
        let report = &cur.rows.0.report;
        let request = self.app().reproducing(report);
        let shown = request.as_ref().map(RunForm::of);
        // The run opens beside the trace when it ends, as Verify's does: Compare says what it
        // reproduced (9.11 B2). The trace by its file: its id names no stored run.
        self.verify_origin
            .replace(Some(report.show_ref().to_owned()));
        batch(|| {
            // The request's duration, not the form's last one (9.11 B2: an 800 ms left by an
            // earlier run ran the reproduction for 800 ms).
            f.duration.set(
                shown
                    .as_ref()
                    .and_then(|s| s.duration.clone())
                    .unwrap_or_default(),
            );
            f.operator.set(String::new());
            let preset = shown.as_ref().and_then(|s| s.preset.clone());
            if let Some(p) = PRESETS.iter().find(|p| Some(**p) == preset.as_deref()) {
                f.preset.set(p);
            }
            f.concurrency.set(
                shown
                    .as_ref()
                    .and_then(|s| s.concurrency)
                    .map(|c| c.to_string())
                    .unwrap_or_default(),
            );
            f.existing.set(String::new());
        });
        self.plan.set(None);
        self.replay.replace(Some(request.unwrap_or_default()));
        self.dialog.set(Some(Dialog::NewRun));
    }

    /// Whether New Run holds a trace's workload, for an operator the user still names.
    pub fn reproduces(&self) -> bool {
        self.replay
            .with(|r| r.as_ref().is_some_and(|r| r.operators.is_empty()))
    }

    /// Ask for run, prove or operator files with the system's open dialog and open them.
    pub fn pick_run_file(&self) {
        use nsh_core::file_dialog::FileFilter;
        if crate::ui::kit::in_terminal() {
            self.ask_path(PathFor::Open, "");
            return;
        }
        let s = *self;
        let dialog = file_dialog()
            .filter(FileFilter::new(
                i18n::tr("open.filter"),
                ["oprobe", "json", "toml"],
            ))
            .button_label(i18n::tr("open.button"));
        self.root.run(|| {
            spawn(async move {
                match dialog.open_files().await {
                    Ok(paths) if paths.is_empty() => {}
                    Ok(paths) => s.open_files(&paths),
                    Err(e) => s.say(e, Tone::Crit),
                }
            })
        });
    }

    /// Ask for an operator file (`op.toml`) for the New Run form.
    pub fn pick_operator_file(&self) {
        use nsh_core::file_dialog::FileFilter;
        let s = *self;
        let dialog =
            file_dialog().filter(FileFilter::new(i18n::tr("runs.operator_file"), ["toml"]));
        self.root.run(|| {
            spawn(async move {
                if let Ok(Some(p)) = dialog.open_file().await {
                    s.form
                        .operator
                        .set(quote_operator_arg(&p.to_string_lossy()));
                }
            })
        });
    }

    /// Open the files the system opens the app with (Open With, a double click), for as long
    /// as the app runs.
    pub fn follow_open_files(&self) {
        let s = *self;
        self.root.run(|| {
            spawn(async move {
                loop {
                    let files = next_open_files().await;
                    if !files.is_empty() {
                        s.open_files(&files);
                        s.focus_window();
                    }
                }
            })
        });
    }

    /// Activate the main window and open any file arguments passed to a second launch of the
    /// desktop app (`next_second_instance`).
    pub fn follow_second_instance(&self) {
        let s = *self;
        self.root.run(|| {
            spawn(async move {
                loop {
                    let inst = next_second_instance().await;
                    let base = std::path::Path::new(&inst.cwd);
                    let files: Vec<std::path::PathBuf> = inst
                        .args
                        .iter()
                        .filter_map(|a| {
                            let p = std::path::Path::new(a);
                            let full = if p.is_absolute() || inst.cwd.is_empty() {
                                p.to_path_buf()
                            } else {
                                base.join(p)
                            };
                            let ext = full.extension()?.to_string_lossy().to_ascii_lowercase();
                            (matches!(ext.as_str(), "oprobe" | "json" | "toml") && full.is_file())
                                .then_some(full)
                        })
                        .collect();
                    if !files.is_empty() {
                        s.open_files(&files);
                    }
                    s.focus_window();
                }
            })
        });
    }

    /// Open files dropped on the window (`file:` URLs): multiple `.oprobe` files open in
    /// Compare; an `op.toml` opens New Run; a `.prove.json` opens its prove verdict.
    /// Open what was dropped on the window: files, or else the first web link that names a
    /// bucket (nsh 0.9 hands a drop's `http(s)` links over beside its files), on which New
    /// Run opens as on a pasted address. A link that names no storage opens nothing.
    pub fn open_dropped(&self, uris: &[String], links: &[String], files: &[(String, Vec<u8>)]) {
        self.drag_over.set(false);
        // Files a drag only promises (macOS: an attachment out of Mail, a download out of a
        // browser) come as their bytes: kept under the data directory, then opened.
        if uris.is_empty() && !files.is_empty() {
            let dir = std::path::Path::new(&self.data_dir()).join("received");
            self.open_files(&keep_dropped(&dir, files));
            return;
        }
        if uris.is_empty() {
            let app = self.app();
            if let Some(target) = links.iter().find_map(|l| app.storage_target_of_link(l)) {
                self.open_target(target);
            }
            return;
        }
        let paths: Vec<std::path::PathBuf> = uris
            .iter()
            .filter_map(|u| file_url_path(u, cfg!(windows)).map(std::path::PathBuf::from))
            .collect();
        self.open_files(&paths);
    }

    /// Ask before deleting runs `ids`: the system's alert in a window (Cancel the default,
    /// Delete destructive), a dialog on a terminal.
    pub fn ask_delete(&self, ids: Vec<String>) {
        if ids.is_empty() || self.alert.get_untracked() {
            return;
        }
        if crate::ui::kit::in_terminal() {
            self.dialog.set(Some(Dialog::Delete(ids)));
            return;
        }
        let n = ids.len();
        let title = if n == 1 {
            i18n::trf("delete.one", &[&ids[0]])
        } else {
            i18n::trf("delete.many", &[&n])
        };
        let answer = nsh_base::alert_dialog()
            .title(title)
            .description(i18n::tr("delete.detail"))
            .cancel("cancel", i18n::tr("dialog.cancel"))
            .destructive("delete", i18n::tr("delete.confirm"))
            .close_on_escape(true)
            .show();
        let s = *self;
        let from_list = self.list_focused.get_untracked();
        self.alert.set(true);
        self.root.run(|| {
            spawn(async move {
                let chosen = answer.await.ok().and_then(|r| r.action);
                s.alert.set(false);
                if chosen.as_deref() == Some("delete") {
                    s.delete_runs(&ids);
                }
                if from_list {
                    s.focus_list();
                }
            })
        });
    }

    /// Move stored runs `ids` to the trash (`App::trash`); the notice offers Undo.
    pub fn delete_runs(&self, ids: &[String]) {
        // The run after the last one deleted, else the one before the first: the neighbour,
        // as a file manager selects (10.x went to the newest run).
        let order: Vec<String> = untracked(|| self.ordered())
            .into_iter()
            .map(|r| r.id)
            .collect();
        let at = |id: &String| order.iter().position(|x| x == id);
        let neighbour = {
            let places: Vec<usize> = ids.iter().filter_map(at).collect();
            let after = places.iter().max().map(|i| i + 1);
            let before = places.iter().min().and_then(|i| i.checked_sub(1));
            after
                .into_iter()
                .chain(before)
                .filter_map(|i| order.get(i))
                .find(|x| !ids.contains(x))
                .cloned()
        };
        let refs: Vec<RunRef> = ids.iter().map(|i| RunRef::from(i.as_str())).collect();
        match self.app().trash(&refs) {
            Ok(t) => {
                let n = t.ids.len();
                let msg = if n == 1 {
                    i18n::trf("delete.moved_one", &[&t.ids[0]])
                } else {
                    i18n::trf("delete.moved_many", &[&n])
                };
                self.say(msg, Tone::Neutral);
                self.trashed.set(Some(t));
            }
            Err(e) => {
                self.say(format!("{e:#}"), Tone::Crit);
                self.refresh();
                return;
            }
        }
        let left: Vec<String> = self
            .selection
            .get_untracked()
            .into_iter()
            .filter(|x| !ids.contains(x))
            .collect();
        self.refresh();
        if left.is_empty() {
            if let Some(id) = neighbour.or_else(|| {
                self.runs.with_untracked(|r| {
                    r.iter()
                        .find(|r| !ids.contains(&r.id))
                        .map(|r| r.id.clone())
                })
            }) {
                self.open_run(&id);
            } else {
                self.selection.set(Vec::new());
                self.current.set(None);
            }
        } else {
            self.show_selection(left);
        }
    }

    /// Undo the last Delete: its runs come back from the trash (`App::restore`).
    pub fn undo_delete(&self) {
        let Some(t) = self.trashed.get_untracked() else {
            return;
        };
        self.trashed.set(None);
        self.notice.set(None);
        match self.app().restore(&t) {
            Ok(()) => {
                self.refresh();
                self.show_selection(t.ids.clone());
            }
            Err(e) => self.say(format!("{e:#}"), Tone::Crit),
        }
    }

    /// The Undo of a Delete is no longer offered: its folder goes to the system's trash where
    /// there is one (else it stays in oprobe's trash, emptied after a week).
    fn let_trash_go(&self) {
        let Some(t) = self.trashed.get_untracked() else {
            return;
        };
        self.trashed.set(None);
        if !crate::ui::kit::in_terminal() {
            let _ = move_to_trash(t.folder);
        }
    }

    /// Compare runs `ids` side by side (each loaded with `App::show`).
    pub fn compare(&self, ids: Vec<String>) {
        let seq = self.next_load_seq();
        let (app, s) = (self.app(), *self);
        let held = self.reads_held();
        self.begin_loading(seq);
        // Each run as it was last opened, when unchanged on disk; the look of the others' files
        // before they are read (to keep them under).
        let runs: Vec<(String, Option<ProfileModel>, Option<FilePrint>)> = ids
            .into_iter()
            .map(|id| {
                let cached = self.cached_model(&id).map(|m| (*m).clone());
                let print = file_print(&self.run_file(&id));
                (id, cached, print)
            })
            .collect();
        self.root.run(|| {
            spawn(async move {
                // Each run reads on a thread of its own (10.x read them one after another); a
                // kept one reads its proves and case again only.
                let res = jobs::off_thread(move || {
                    held();
                    std::thread::scope(|sc| {
                        let loads: Vec<_> = runs
                            .into_iter()
                            .map(|(id, cached, print)| {
                                let app = &app;
                                sc.spawn(move || {
                                    let (m, read) = match cached {
                                        Some(mut m) => {
                                            let (proves, case) =
                                                data::proves_and_case(app, &id, &m.id.clone());
                                            if let Some(proves) = proves {
                                                m.proves = proves;
                                            }
                                            m.case = case;
                                            (m, false)
                                        }
                                        None => (data::profile(app, &id)?, true),
                                    };
                                    anyhow::Ok((id, m, print.filter(|_| read)))
                                })
                            })
                            .collect();
                        loads
                            .into_iter()
                            .map(|h| h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
                            .collect::<anyhow::Result<Vec<_>>>()
                    })
                    .map_err(|e| format!("{e:#}"))
                })
                .await;
                if s.load_seq.with(|g| *g) != seq {
                    return;
                }
                s.end_loading();
                let res = res.map(|r| {
                    r.map(|loaded| {
                        loaded
                            .into_iter()
                            .map(|(id, m, print)| {
                                if let Some(print) = print {
                                    s.keep_model(&id, print, &m);
                                }
                                m
                            })
                            .collect::<Vec<_>>()
                    })
                });
                match res {
                    Some(Ok(mut ms)) => {
                        // By time, oldest first, whatever the selection's order: the first is
                        // the baseline the others change from (9.x defect 5). A start is
                        // stamped to the second; runs of the same second go by id, as the
                        // store lists them (the selection's order made the baseline whichever
                        // was picked first).
                        ms.sort_by(|a, b| {
                            let key = |m: &ProfileModel| {
                                (m.rows.0.report.run.started_at.clone(), m.id.clone())
                            };
                            key(a).cmp(&key(b))
                        });
                        s.compared.set(ms.into_iter().map(Rc::new).collect())
                    }
                    res => {
                        s.compared.set(Vec::new());
                        s.say(
                            match res {
                                Some(Err(e)) => e,
                                _ => i18n::tr("app.failed").to_owned(),
                            },
                            Tone::Crit,
                        )
                    }
                }
            })
        });
    }

    // ---------------------------------------------------------------------------------
    // Operator and Prove
    // ---------------------------------------------------------------------------------

    /// Change one operator value (`""`: back to the run's value).
    pub fn edit(&self, path: &str, value: &str) {
        let (base, base_http) = self
            .current
            .with_untracked(|c| {
                c.as_ref().map(|c| {
                    (
                        data::value_of(&c.operator, path),
                        data::value_of(&c.operator, "layers.concurrent_limit.http"),
                    )
                })
            })
            .unwrap_or_default();
        self.edits.update(|e| {
            let v = value.trim();
            if v.is_empty() || v == base {
                e.remove(path);
            } else {
                e.insert(path.to_owned(), v.to_owned());
            }
            // `ConcurrentLimitLayer` requires `http` to be set: seed a sensible default when
            // toggled on so the switch stays ON cleanly instead of snapping back off.
            if path == "layers.concurrent_limit"
                && v == "on"
                && base_http.is_empty()
                && !e.contains_key("layers.concurrent_limit.http")
            {
                e.insert("layers.concurrent_limit.http".to_owned(), "32".to_owned());
            }
            // Switching a layer off drops the changes to its parameters.
            if v == "off" && data::layer_of(path).is_none() {
                let prefix = format!("{path}.");
                e.retain(|k, _| !k.starts_with(&prefix));
            }
        });
    }

    /// Prove finding `code`'s remedy as its `next` command does (`oprobe prove RUN CODE`, on the
    /// objective it is proved on): `App::prove` sizes the remedy from the run and proves it.
    /// Changes made by hand are dropped (they would be proved instead).
    pub fn prove_remedy(&self, code: &str) {
        batch(|| {
            self.edits.set(BTreeMap::new());
            let objective = self.current.with_untracked(|m| {
                m.as_ref().map_or_else(
                    || ProveObjective::of_finding(code),
                    |m| ProveObjective::of(&m.rows.0.report, code),
                )
            });
            self.objective.set(objective);
            self.prove_finding.set(Some(code.to_owned()));
            self.page.set(Page::Operator);
        });
        self.start_prove();
    }

    /// Prove the current changes as they are (`with`: the user's own values) or, without any,
    /// the chosen finding's remedy, else the whole operator (every remedy in turn), sized by
    /// `App::prove`.
    pub fn start_prove(&self) {
        if self.proving() {
            return;
        }
        let Some(cur) = self.current.get_untracked() else {
            return;
        };
        // A trace has no workload to prove on: its remedies are proved on a reproduction
        // (9.10 B5: the finding's button, the menu and the shortcut reached core's refusal).
        if cur.rows.0.report.is_trace() {
            self.reproduce();
            return;
        }
        let with = data::prove_with(&self.edits.get_untracked());
        let finding = if with.is_empty() {
            self.prove_finding.get_untracked()
        } else {
            None
        };
        let whole = with.is_empty() && finding.is_none();
        let budget =
            Some(self.prove_budget.get_untracked().trim().to_owned()).filter(|b| !b.is_empty());
        let req = ProveRequest {
            run: cur.id.clone(),
            finding,
            with,
            // The whole operator: each step is judged on its finding's own objective.
            objective: (!whole).then(|| self.objective.get_untracked()),
            budget,
            pairs: self.prove_pairs.get_untracked(),
            ..Default::default()
        };
        let base = cur.operator.clone();
        // The lab is local and its data goes with it. Every other target is planned first, as
        // its runs are: a proof is many of them.
        if base.url.starts_with("lab://") {
            self.launch_prove(req, base);
        } else {
            self.plan_prove(req, base);
        }
    }

    /// Show core's plan of prove `req` (its dry run) before it starts.
    fn plan_prove(&self, req: ProveRequest, base: crate::operator::OperatorSpec) {
        let seq = self.prove_ask_seq.with(|n| n.wrapping_add(1));
        self.prove_ask_seq.replace(seq);
        let (app, s, asked) = (self.app(), *self, req.clone());
        self.prove_ask.replace(Some((req, base)));
        self.prove_plan.set(Some(PlanState::Planning));
        self.dialog.set(Some(Dialog::Prove));
        self.root.run(|| {
            spawn(async move {
                let res = jobs::off_thread(move || jobs::prove_plan(&app, asked)).await;
                if s.prove_ask_seq.with(|n| *n) != seq
                    || s.dialog.get_untracked() != Some(Dialog::Prove)
                {
                    return;
                }
                s.prove_plan.set(Some(match res {
                    Some(Ok(p)) => PlanState::Ready(Rc::new(p)),
                    Some(Err(e)) => PlanState::Failed(e),
                    None => PlanState::Failed(i18n::tr("app.failed").to_owned()),
                }));
            })
        });
    }

    /// Start the prove whose plan is shown.
    pub fn confirm_prove(&self) {
        if !matches!(self.prove_plan.get_untracked(), Some(PlanState::Ready(_))) {
            return;
        }
        let ask = self.prove_ask.with(|a| a.clone());
        self.dialog.set(None);
        if let Some((req, base)) = ask.filter(|_| !self.proving()) {
            self.launch_prove(req, base);
        }
    }

    fn launch_prove(&self, req: ProveRequest, base: crate::operator::OperatorSpec) {
        let run_id = req.run.clone();
        let job = Job::prove(self.app(), req, base);
        jobs::track(&job);
        self.ask_notifications();
        self.dismiss();
        self.prove_run_id.set(Some(run_id));
        self.prove_state.set(Some(job.peek()));
        self.proving_state.set(Some(job.peek()));
        self.prove_job.replace(Some(job));
    }

    /// A prove of run `id` is running (its case is *proving*).
    pub fn proving_run(&self, id: &str) -> bool {
        self.proving() && self.prove_run_id.with(|r| r.as_deref() == Some(id))
    }

    pub fn stop_prove(&self) {
        if let Some(j) = self.prove_job.with(|j| j.clone()) {
            j.stop();
        }
    }

    /// Save the change prove `p` proved: into the run's operator file, else to a file the user
    /// names.
    pub fn save_proven(&self, p: &jobs::Proved) {
        let has_file = self
            .current
            .with_untracked(|c| c.as_ref().is_some_and(|m| m.operator_file.is_some()));
        if has_file {
            self.save_proven_to_file(&p.run_id, &p.change);
        } else {
            self.save_operator_as(&p.run_id, p.change.clone());
        }
    }

    /// Write a proven change back into the run's `op.toml` file (`App::save_operator`).
    pub fn save_proven_to_file(&self, origin_run_id: &str, edits: &[String]) {
        let Some(cur) = self.current.get_untracked() else {
            return;
        };
        if !origin_run_id.is_empty() && cur.id != origin_run_id {
            return;
        }
        let Some(path) = cur.operator_file.clone() else {
            return;
        };
        match self.app().save_operator(
            &path.to_string_lossy(),
            &cur.operator,
            &cur.operator_ref,
            edits,
        ) {
            Ok(saved) => {
                self.record_saved(&cur.id, &saved);
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                // The run keeps the operator it ran with (9.9 showed the saved values as the
                // run's, while Run Again ran the old ones, B8): running the file is Verify.
                self.edits.set(BTreeMap::new());
                self.say(i18n::trf("operator.saved_toml", &[&name]), Tone::Ok);
                self.saved_offer
                    .set(Some((path.display().to_string(), cur.id.clone())));
            }
            Err(e) => self.say(format!("{e:#}"), Tone::Crit),
        }
    }

    /// Save the current run's operator with `edits` to a newly chosen `op.toml` file.
    pub fn save_operator_as(&self, origin_run_id: &str, edits: Vec<String>) {
        use nsh_core::file_dialog::FileFilter;
        if crate::ui::kit::in_terminal() {
            self.save_ask
                .replace(Some((origin_run_id.to_owned(), edits)));
            self.ask_path(PathFor::Save, "op.toml");
            return;
        }
        let (s, origin) = (*self, origin_run_id.to_owned());
        let dialog = file_dialog()
            .file_name("op.toml")
            .filter(FileFilter::new(i18n::tr("runs.operator_file"), ["toml"]));
        self.root.run(|| {
            spawn(async move {
                match dialog.save_file().await {
                    Ok(Some(path)) => {
                        if let Err(e) = s.save_operator_to(&path.to_string_lossy(), &origin, &edits)
                        {
                            s.say(e, Tone::Crit)
                        }
                    }
                    Ok(None) => {}
                    Err(e) => s.say(e, Tone::Crit),
                }
            })
        });
    }

    /// Save the current run's operator with `edits` to `dest` (`App::save_operator`).
    fn save_operator_to(
        &self,
        dest: &str,
        origin_run_id: &str,
        edits: &[String],
    ) -> Result<(), String> {
        let Some(cur) = self
            .current
            .get_untracked()
            .filter(|c| origin_run_id.is_empty() || c.id == origin_run_id)
        else {
            return Ok(());
        };
        // Resolve unredacted operator from `[operators.NAME]` in config.toml when the run came
        // from a named operator, preserving its `${ENV}` placeholders and secrets, while keeping
        // the run's layers/read/write/http settings.
        let base_spec = crate::operator::resolve::save_base(
            &cur.operator,
            &cur.operator_ref,
            self.app().config().ok().as_deref(),
        );
        let saved = self
            .app()
            .save_operator(dest, &base_spec, &cur.operator_ref, edits)
            .map_err(|e| format!("{e:#}"))?;
        self.record_saved(&cur.id, &saved);
        let name = saved
            .file
            .as_ref()
            .and_then(|f| f.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| saved.to.clone());
        // The run keeps the operator it ran with (B8): running the file is Verify.
        self.edits.set(BTreeMap::new());
        if let Ok(cfg_ops) = self.app().configured_operators() {
            self.configured.set(cfg_ops);
        }
        self.say(i18n::trf("operator.saved_toml", &[&name]), Tone::Ok);
        // A config file's entry is no file to run.
        if let Some(f) = saved.file {
            self.saved_offer
                .set(Some((f.display().to_string(), cur.id.clone())));
        }
        Ok(())
    }

    /// Ask for a file's path (a terminal has no file dialog).
    pub fn ask_path(&self, what: PathFor, first: &str) {
        self.path.set(first.to_owned());
        self.path_error.set(None);
        self.dialog.set(Some(Dialog::Path(what)));
    }

    /// The path typed is the one: open the file, or save to it. The dialog stays and says why
    /// when that fails.
    pub fn submit_path(&self, what: PathFor) {
        let typed = self.path.get_untracked();
        let typed = typed.trim();
        let path = match typed.strip_prefix("~/").zip(std::env::home_dir()) {
            Some((rest, home)) => home.join(rest).to_string_lossy().into_owned(),
            None => typed.to_owned(),
        };
        let done = match what {
            _ if path.is_empty() => Err(i18n::tr("path.empty").to_owned()),
            PathFor::Open if !std::path::Path::new(&path).is_file() => {
                Err(i18n::trf("path.no_file", &[&path]))
            }
            PathFor::Open => {
                // Before the file opens: an operator file opens a dialog of its own.
                self.dialog.set(None);
                self.open_file(&path);
                return;
            }
            PathFor::Save => match self.save_ask.with(|a| a.clone()) {
                Some((run, edits)) => self.save_operator_to(&path, &run, &edits),
                None => Ok(()),
            },
        };
        match done {
            Ok(()) => self.dialog.set(None),
            Err(e) => self.path_error.set(Some(e)),
        }
    }

    // ---------------------------------------------------------------------------------
    // Quitting and closing
    // ---------------------------------------------------------------------------------

    /// The user asked to quit (Quit, Exit, ⌘Q / Ctrl+Q, the main window's close button): while
    /// a run or a prove goes on, ask first ("Stop and Quit" or Cancel); else quit.
    /// A terminal does not ask, as its Ctrl+C does not: it stops the job and shows the wait.
    pub fn request_quit(&self) {
        // Already quitting: the Quitting dialog shows the wait.
        if self.quit_since.with(|q| q.is_some()) {
            return;
        }
        if !untracked(|| self.running() || self.proving()) {
            quit();
            return;
        }
        if crate::ui::kit::in_terminal() {
            self.stop_and_quit();
            return;
        }
        if self.alert.get_untracked() {
            return;
        }
        let answer = nsh_base::alert_dialog()
            .title(i18n::tr(if self.proving() {
                "quit.title_prove"
            } else {
                "quit.title_run"
            }))
            .description(i18n::tr("quit.detail"))
            .cancel("cancel", i18n::tr("dialog.cancel"))
            .destructive("quit", i18n::tr("quit.confirm"))
            .close_on_escape(true)
            .show();
        let s = *self;
        self.alert.set(true);
        self.root.run(|| {
            spawn(async move {
                let chosen = answer.await.ok().and_then(|r| r.action);
                s.alert.set(false);
                if chosen.as_deref() == Some("quit") {
                    s.stop_and_quit();
                } else {
                    // Kept running: a logout or shutdown that asked is cancelled.
                    nsh_core::element::desktop::cancel_quit_request();
                }
            })
        });
    }

    /// Stop the jobs, then quit once they have removed their test data: the Quitting dialog
    /// shows the wait (`poll` follows it). After `STOP_GRACE` it gives up, says what was left
    /// and offers to quit anyway.
    pub fn stop_and_quit(&self) {
        jobs::stop_all();
        self.quit_since.replace(Some(std::time::Instant::now()));
        self.follow_quit();
        if self.quit_since.with(|q| q.is_some()) {
            self.dialog.set(Some(Dialog::Quitting));
        }
    }

    /// How long quitting waits for the jobs it stops.
    pub fn stop_grace(&self) -> Duration {
        self.stop_grace.with(|g| *g)
    }

    /// Quit once the stopped jobs have ended; until then say how the wait goes.
    fn follow_quit(&self) {
        let Some(since) = self.quit_since.with(|q| *q) else {
            return;
        };
        let left = jobs::left();
        if left.is_empty() {
            self.quit_since.replace(None);
            quit();
            return;
        }
        let waited = since.elapsed();
        let now = Quitting {
            waited_s: waited.as_secs(),
            left,
            gave_up: waited >= self.stop_grace(),
        };
        if self.quitting.with_untracked(|q| q.as_ref() != Some(&now)) {
            self.quitting.set(Some(now));
        }
    }

    /// Quit without waiting any longer for the jobs quitting gave up on (what they left is
    /// in the log).
    pub fn quit_anyway(&self) {
        self.quit_since.replace(None);
        report_left(&jobs::abandon());
        quit();
    }

    /// Read the case of run `id` again, when it is the run shown: a prove of it ended.
    fn reload_case(&self, id: &str) {
        let (app, s, id) = (self.app(), *self, id.to_owned());
        self.root.run(|| {
            spawn(async move {
                let run = id.clone();
                let case = jobs::off_thread(move || app.case(&RunRef::from(run.as_str()))).await;
                let Some(Ok(case)) = case else { return };
                s.current.update(|cur| {
                    if let Some(m) = cur.as_mut().filter(|m| m.id == id) {
                        let mut next = (**m).clone();
                        next.case = case;
                        *cur = Some(Rc::new(next));
                    }
                });
            })
        });
    }

    /// A prove of run `origin` ended with `p`: read to screen readers when its page shows, else
    /// a notice that offers it.
    fn tell_proved(&self, origin: &str, p: &jobs::Proved, shown: bool) {
        let line = i18n::trf(
            "notify.prove_result",
            &[
                &origin.rsplit('-').next().unwrap_or(origin),
                &i18n::tr(p.verdict_key()),
                &i18n::tr(crate::ui::views::proved::objective_key(p.objective)),
                &crate::ui::fmt::delta(p.delta.0),
            ],
        );
        if shown {
            announce_for_accessibility(line);
        } else {
            self.say(line, Tone::Neutral);
            self.proved_offer.set(Some(origin.to_owned()));
        }
    }

    /// When a job ends while the window is in the background: a notification and the Dock's
    /// or taskbar's attention.
    fn tell_in_background(&self, id: String, title: String, body: String) {
        if crate::ui::kit::in_terminal() {
            return;
        }
        let Some(w) = self.window.get_untracked() else {
            return;
        };
        if untracked(|| w.state()).is_none_or(|st| st.focused) {
            return;
        }
        let opens = id != "job";
        let mut n = nsh_core::notifications::Notification::new(id, title, body);
        if opens {
            // A press anywhere on it opens the result too ([`Self::follow_notification_presses`]).
            n = n.action("show", i18n::tr("notify.show"));
        }
        let _ = show_notification(n);
        w.request_attention(false);
        let n = self.unseen.with(|n| *n + 1);
        self.unseen.replace(n);
        set_badge(n);
    }

    // ---------------------------------------------------------------------------------

    /// Copy the jobs' states into the signals; act on the ones that ended.
    fn poll(&self) {
        self.follow_quit();
        if let Some(job) = self.run_job.with(|j| j.clone()) {
            let st = job.peek();
            let ended = st.outcome.clone();
            if self.run_state.with_untracked(|s| s.as_ref() != Some(&st)) {
                self.run_state.set(Some(st));
            }
            if let Some(o) = ended {
                self.run_job.replace(None);
                self.refresh();
                let about = match &o {
                    Outcome::Ran(ids) if ids.len() == 1 => format!("run:{}", ids[0]),
                    Outcome::Ran(ids) if ids.len() > 1 => format!("runs:{}", ids.join(" ")),
                    _ => "job".to_owned(),
                };
                self.tell_in_background(
                    about,
                    i18n::tr(match &o {
                        Outcome::Failed { .. } => "notify.run_failed",
                        Outcome::Stopped => "notify.run_stopped",
                        _ => "notify.run_done",
                    })
                    .to_owned(),
                    self.running_label.get_untracked(),
                );
                let origin = self.run_origin.with(|o| o.clone());
                self.run_origin.replace(None);
                match o {
                    // A verifying run opens beside the run it verifies: Compare says what the
                    // prove expected and what this run observed.
                    Outcome::Ran(ids) if ids.len() == 1 && origin.is_some() => {
                        self.show_selection(vec![origin.unwrap_or_default(), ids[0].clone()])
                    }
                    Outcome::Ran(ids) if ids.len() == 1 => {
                        self.page.set(Page::Profile);
                        self.open_run(&ids[0])
                    }
                    Outcome::Ran(ids) if ids.len() > 1 => self.show_selection(ids),
                    Outcome::Failed { message, hint, run } => {
                        if let Some(id) = run {
                            self.open_run(&id);
                        }
                        self.say(
                            match hint {
                                Some(h) => format!("{message} — {h}"),
                                None => message,
                            },
                            Tone::Crit,
                        )
                    }
                    _ => {}
                }
            }
        }
        if let Some(job) = self.prove_job.with(|j| j.clone()) {
            let st = job.peek();
            let ended = st.outcome.clone();
            let origin = self.prove_run_id.get_untracked();
            let on_origin = self
                .current
                .with_untracked(|c| c.as_ref().map(|m| m.id.clone()))
                == origin;
            let running = ended.is_none().then(|| st.clone());
            if self.proving_state.with_untracked(|s| *s != running) {
                self.proving_state.set(running);
            }
            if on_origin && self.prove_state.with_untracked(|s| s.as_ref() != Some(&st)) {
                self.prove_state.set(Some(st));
            }
            if let Some(o) = ended {
                self.prove_job.replace(None);
                self.prove_run_id.set(None);
                self.refresh();
                if let Some(run) = &origin {
                    self.reload_case(run);
                }
                if let (Some(origin), Outcome::Proved(p)) = (&origin, &o) {
                    let shown = on_origin && self.page.get_untracked() == Page::Operator;
                    self.tell_proved(origin, p, shown);
                }
                if on_origin && let Outcome::Proved(ref p) = o {
                    self.current.update(|cur| {
                        if let Some(m) = cur {
                            let mut next = (**m).clone();
                            next.proves.retain(|x| x.prove_id != p.prove_id);
                            next.proves.insert(0, (**p).clone());
                            *cur = Some(Rc::new(next));
                        }
                    });
                }
                let body = match &o {
                    Outcome::Proved(p) => i18n::tr(p.verdict_key()).to_owned(),
                    Outcome::Failed { message, .. } => message.clone(),
                    _ => String::new(),
                };
                self.tell_in_background(
                    origin
                        .as_ref()
                        .map(|r| format!("prove:{r}"))
                        .unwrap_or_else(|| "job".to_owned()),
                    i18n::tr("notify.prove_done").to_owned(),
                    body,
                );
                if let Outcome::Failed { message, hint, .. } = o {
                    self.say(
                        match hint {
                            Some(h) => format!("{message} — {h}"),
                            None => message,
                        },
                        Tone::Crit,
                    );
                }
            }
        }
    }
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

/// Stop the running jobs when the app quits and wait (at most `grace`) for their cleanup;
/// what a job then left behind is said on stderr and in the log.
pub fn finish_jobs(grace: Duration) {
    if jobs::busy() {
        if !grace.is_zero() {
            oprobe_core::output::stderr_line(
                "oprobe: stopping the running job and cleaning up its test data…",
            );
        }
        report_left(&jobs::shutdown(grace));
    }
}

/// Say what quitting left behind (stderr, and the log a desktop launch has instead).
fn report_left(left: &[jobs::Left]) {
    for l in left {
        let line = jobs::left_line(l);
        oprobe_core::output::stderr_line(format_args!("oprobe: {line}"));
        crate::ui::log_fatal(&line);
    }
}

/// `%XX` escapes of a `file:` URL's path decoded.
fn percent_decode(p: &str) -> String {
    let b = p.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The path of a `file:` URL (`windows`: as Windows writes it): `file:///x` and
/// `file://localhost/x` are local, `file://server/share/x` a share (`\\server\share\x` on
/// Windows, `//server/share/x` elsewhere; 10.x made it a relative path). `None` for another
/// scheme.
fn file_url_path(url: &str, windows: bool) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let path = percent_decode(path);
    let local = host.is_empty() || host.eq_ignore_ascii_case("localhost");
    Some(match (local, windows) {
        // `file:///C:/x`.
        (true, true) => path.trim_start_matches('/').to_owned(),
        (true, false) => path,
        (false, true) => format!(r"\\{host}{}", path.replace('/', r"\")),
        (false, false) => format!("//{host}{path}"),
    })
}

/// Write the files a drag promised (`(name, bytes)`) into `dir`, each under its own name
/// without its folders (nothing lands outside `dir`); the paths written.
fn keep_dropped(dir: &std::path::Path, files: &[(String, Vec<u8>)]) -> Vec<std::path::PathBuf> {
    if std::fs::create_dir_all(dir).is_err() {
        return Vec::new();
    }
    files
        .iter()
        .filter_map(|(name, bytes)| {
            let name = std::path::Path::new(name).file_name()?;
            let path = dir.join(name);
            std::fs::write(&path, bytes).ok()?;
            Some(path)
        })
        .collect()
}

/// A file's modification time and length.
type FilePrint = (std::time::SystemTime, u64);

/// A file's modification time and length (`None`: it is not there).
fn file_print(path: &std::path::Path) -> Option<FilePrint> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

#[cfg(test)]
mod tests {
    /// §5 native 10: a `file:` URL with a host is a share (Windows' UNC path, `//server/share`
    /// elsewhere), not a path relative to the working directory.
    #[test]
    fn file_urls_with_a_host_are_shares() {
        use super::file_url_path as p;
        assert_eq!(
            p("file://server/share/a.oprobe", true).as_deref(),
            Some(r"\\server\share\a.oprobe")
        );
        assert_eq!(
            p("file:///C:/runs/a%20b.oprobe", true).as_deref(),
            Some("C:/runs/a b.oprobe")
        );
        assert_eq!(
            p("file://localhost/C:/a.oprobe", true).as_deref(),
            Some("C:/a.oprobe")
        );
        assert_eq!(
            p("file:///tmp/a.oprobe", false).as_deref(),
            Some("/tmp/a.oprobe")
        );
        assert_eq!(
            p("file://localhost/tmp/a.oprobe", false).as_deref(),
            Some("/tmp/a.oprobe")
        );
        assert_eq!(
            p("file://nas/share/a.oprobe", false).as_deref(),
            Some("//nas/share/a.oprobe")
        );
        assert_eq!(p("https://x/y", false), None);
    }

    /// §5 native 10: files a drag only promises (their bytes, no path) are kept where the app
    /// can open them, under a name of their own that cannot leave that folder.
    #[test]
    fn promised_files_are_kept_to_open() {
        let dir = tempfile::tempdir().unwrap();
        let kept = super::keep_dropped(
            dir.path(),
            &[
                ("a.oprobe".to_owned(), b"one".to_vec()),
                ("../../b.toml".to_owned(), b"two".to_vec()),
            ],
        );
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|p| p.starts_with(dir.path())), "{kept:?}");
        assert_eq!(std::fs::read(&kept[0]).unwrap(), b"one");
        assert!(kept[1].to_string_lossy().ends_with("b.toml"));
    }

    #[test]
    fn dropped_file_urls_decode_to_paths() {
        if !cfg!(windows) {
            assert_eq!(
                super::percent_decode("/tmp/a%20b.oprobe"),
                "/tmp/a b.oprobe"
            );
            assert_eq!(super::percent_decode("/x/%E4%B8%AD.oprobe"), "/x/中.oprobe");
            assert_eq!(super::percent_decode("/bad%2"), "/bad%2");
        }
    }
}
