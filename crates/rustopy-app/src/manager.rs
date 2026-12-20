//! The application: owns every transfer window and decides who runs when.
//!
//! Everything here lives on the UI thread. Worker threads of the engine talk
//! to it through `slint::invoke_from_event_loop`, never by touching windows.

use crate::bridge::{self, Models};
use crate::explorer::{self, ExplorerHook};
use crate::ipc::Request;
use crate::monitor::Monitor;
use crate::settings::{Concurrency, Settings, ThemeMode};
use crate::tray::{Tray, TrayCommand};
use crate::ui::{SettingsWindow, Theme, TransferWindow};
use crate::{format, platform, view};
use rustopy_core::hash::compare_files;
use rustopy_core::{
    AddError, Callbacks, Conflict, ConflictPolicy, Control, Decision, Event, FileInfo, Job,
    JobConfig, JobKind, JobState, Resolution,
};
use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Runs `f` with the application, if it exists. UI thread only.
fn with_app(f: impl FnOnce(&Rc<App>)) {
    let app = APP.with(|a| a.borrow().clone());
    if let Some(app) = app {
        f(&app);
    }
}

/// Where the engine thread parks while the user decides about a conflict.
type ConflictSlot = Arc<Mutex<Option<mpsc::Sender<Decision>>>>;

/// Engine → UI bridge for one job.
struct UiCallbacks {
    id: u64,
    slot: ConflictSlot,
}

impl Callbacks for UiCallbacks {
    fn conflict(&self, conflict: &Conflict, ctl: &Control) -> Decision {
        let skip = Decision { resolution: Resolution::Skip, apply_to_all: false };
        let (tx, rx) = mpsc::channel();
        *self.slot.lock().expect("conflict slot poisoned") = Some(tx);

        let (id, conflict) = (self.id, conflict.clone());
        if slint::invoke_from_event_loop(move || with_app(|a| a.show_conflict(id, conflict))).is_err() {
            return skip;
        }
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(decision) => return decision,
                Err(RecvTimeoutError::Timeout) if ctl.is_cancelled() => return skip,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return skip,
            }
        }
    }

    fn event(&self, event: &Event) {
        if let Event::Finished(state) = event {
            let (id, state) = (self.id, *state);
            let _ = slint::invoke_from_event_loop(move || with_app(|a| a.on_finished(id, state)));
        }
    }
}

struct Entry {
    id: u64,
    key: (String, JobKind),
    job: Job,
    window: TransferWindow,
    models: Models,
    slot: ConflictSlot,
    conflict: RefCell<Option<Conflict>>,
    done_handled: Cell<bool>,
    _drop_guard: RefCell<Option<platform::DropGuard>>,
}

pub struct App {
    settings: RefCell<Settings>,
    entries: RefCell<Vec<Rc<Entry>>>,
    next_id: Cell<u64>,
    timer: Timer,
    settings_window: RefCell<Option<SettingsWindow>>,
    monitor: RefCell<Monitor>,
    resources: RefCell<String>,
    last_resources: Cell<Instant>,
    last_theme_check: Cell<Instant>,
    tray: RefCell<Option<Tray>>,
    explorer: RefCell<Option<ExplorerHook>>,
    dark: Cell<bool>,
    quit_pending: Cell<bool>,
}

fn dest_key(dest: &Path) -> String {
    dest.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase()
}

fn describe(info: &FileInfo) -> String {
    let when = info
        .modified
        .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%b %d, %Y %H:%M").to_string())
        .unwrap_or_else(|| "unknown date".into());
    format!("{} · {}", format::bytes(info.size), when)
}

fn bring_to_front(window: &TransferWindow) {
    window.window().set_minimized(false);
    let _ = window.show();
}

const RETRY_CHOICES: [u32; 4] = [0, 1, 3, 5];
const CONFLICT_CHOICES: [ConflictPolicy; 5] = [
    ConflictPolicy::Ask,
    ConflictPolicy::Replace,
    ConflictPolicy::Skip,
    ConflictPolicy::KeepBoth,
    ConflictPolicy::ReplaceIfNewer,
];

impl App {
    fn new(settings: Settings) -> App {
        App {
            settings: RefCell::new(settings),
            entries: RefCell::new(Vec::new()),
            next_id: Cell::new(1),
            timer: Timer::default(),
            settings_window: RefCell::new(None),
            monitor: RefCell::new(Monitor::new()),
            resources: RefCell::new(String::new()),
            last_resources: Cell::new(Instant::now() - Duration::from_secs(10)),
            last_theme_check: Cell::new(Instant::now()),
            tray: RefCell::new(None),
            explorer: RefCell::new(None),
            dark: Cell::new(true),
            quit_pending: Cell::new(false),
        }
    }

    fn entry(&self, id: u64) -> Option<Rc<Entry>> {
        self.entries.borrow().iter().find(|e| e.id == id).cloned()
    }

    // ------------------------------------------------------------ requests

    fn handle(self: &Rc<Self>, request: Request) {
        match request {
            Request::Transfer { kind, dest, sources } => self.submit(kind, dest, sources),
            Request::Show => self.show_all(),
            Request::Settings => self.open_settings(),
            Request::Quit => self.request_quit(),
        }
    }

    /// Starts a transfer, or adds to the running one that has the same
    /// destination and kind.
    fn submit(self: &Rc<Self>, kind: JobKind, dest: PathBuf, sources: Vec<PathBuf>) {
        let key = (dest_key(&dest), kind);
        let existing = self
            .entries
            .borrow()
            .iter()
            .find(|e| e.key == key && !e.job.state().is_terminal())
            .cloned();

        if let Some(entry) = existing {
            match entry.job.add_sources(sources.clone()) {
                Ok(()) => {
                    bring_to_front(&entry.window);
                    return;
                }
                Err(AddError::Finished) => {} // it just ended: start a fresh job below
                Err(e) => {
                    platform::notify("Rustopy can't transfer that", &e.to_string());
                    return;
                }
            }
        }
        self.create_entry(kind, dest, sources);
    }

    fn create_entry(self: &Rc<Self>, kind: JobKind, dest: PathBuf, sources: Vec<PathBuf>) {
        let settings = self.settings.borrow().clone();
        let mut cfg = JobConfig::new(kind, dest.clone());
        cfg.conflict = settings.conflict;
        cfg.retries = settings.retries;
        cfg.skip_duplicates = settings.skip_duplicates;
        cfg.hash_duplicates = settings.hash_duplicates;
        cfg.verify = settings.verify;

        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let slot: ConflictSlot = Arc::default();
        let job = Job::new(cfg, Arc::new(UiCallbacks { id, slot: slot.clone() }));
        if let Err(e) = job.add_sources(sources) {
            platform::notify("Rustopy can't transfer that", &e.to_string());
            return;
        }

        let window = match TransferWindow::new() {
            Ok(w) => w,
            Err(e) => {
                tracing::error!(error = %e, "could not create a transfer window");
                return;
            }
        };
        window.global::<Theme>().set_dark(self.dark.get());
        let models = Models::attach(&window);
        self.wire_window(&window, id);

        let entry = Rc::new(Entry {
            id,
            key: (dest_key(&dest), kind),
            job,
            window,
            models,
            slot,
            conflict: RefCell::new(None),
            done_handled: Cell::new(false),
            _drop_guard: RefCell::new(None),
        });

        let _ = entry.window.show();
        platform::style_window(entry.window.window());
        let weak = entry.window.as_weak();
        let guard = platform::install_drop_target(
            entry.window.window(),
            move |hovering| {
                if let Some(w) = weak.upgrade() {
                    w.set_drop_active(hovering);
                }
            },
            move |paths| with_app(|a| a.add_dropped(id, paths)),
        );
        *entry._drop_guard.borrow_mut() = guard;

        self.entries.borrow_mut().push(entry.clone());
        self.pump();
        self.refresh(&entry);
        self.ensure_timer();
    }

    fn wire_window(&self, window: &TransferWindow, id: u64) {
        window.on_pause_clicked(move || with_app(|a| a.pause(id)));
        window.on_resume_clicked(move || with_app(|a| a.resume(id)));
        window.on_cancel_confirmed(move || with_app(|a| a.cancel(id)));
        window.on_confirm_dismissed(move || with_app(|a| a.quit_pending.set(false)));
        window.on_close_clicked(move || with_app(|a| a.close_clicked(id)));
        window.on_settings_clicked(move || with_app(|a| a.open_settings()));
        window.on_open_folder_clicked(move || with_app(|a| a.open_folder(id)));
        window.on_retry_failed_clicked(move || with_app(|a| a.retry(id)));
        window.on_view_changed(move || with_app(|a| a.refresh_by_id(id)));
        window.on_conflict_chosen(move |action, all, name| {
            with_app(|a| a.conflict_chosen(id, action, all, name.to_string()))
        });
        window.on_conflict_compare_clicked(move || with_app(|a| a.compare(id)));

        let weak = window.as_weak();
        window.on_minimize_clicked(move || {
            if let Some(w) = weak.upgrade() {
                w.window().set_minimized(true);
            }
        });
        // Alt+F4 and friends take the same path as the close button.
        window.window().on_close_requested(move || {
            with_app(|a| a.close_clicked(id));
            CloseRequestResponse::KeepWindowShown
        });
    }

    // ------------------------------------------------------------ queue

    /// Starts queued jobs while there is room under the concurrency limit.
    fn pump(&self) {
        let limit = self.settings.borrow().concurrency.limit();
        let entries: Vec<_> = self.entries.borrow().clone();
        let mut running = entries.iter().filter(|e| e.job.state() == JobState::Running).count();
        for entry in entries {
            if running >= limit {
                break;
            }
            if entry.job.state() == JobState::Queued {
                entry.job.start();
                running += 1;
            }
        }
    }

    fn pause(&self, id: u64) {
        if let Some(e) = self.entry(id) {
            e.job.pause();
            self.pump(); // a paused job frees its slot
        }
    }

    fn resume(&self, id: u64) {
        if let Some(e) = self.entry(id) {
            e.job.resume();
        }
    }

    fn cancel(self: &Rc<Self>, id: u64) {
        if let Some(e) = self.entry(id) {
            e.job.cancel();
        }
    }

    fn retry(&self, id: u64) {
        if let Some(e) = self.entry(id) {
            if e.job.retry_failed() > 0 {
                e.done_handled.set(false);
            }
        }
    }

    fn add_dropped(self: &Rc<Self>, id: u64, paths: Vec<PathBuf>) {
        if let Some(e) = self.entry(id) {
            let cfg = e.job.config();
            self.submit(cfg.kind, cfg.dest.clone(), paths);
        }
    }

    fn open_folder(&self, id: u64) {
        if let Some(e) = self.entry(id) {
            platform::open_folder(&e.job.config().dest);
        }
    }

    // ------------------------------------------------------------ windows

    fn close_clicked(self: &Rc<Self>, id: u64) {
        let Some(e) = self.entry(id) else { return };
        if e.job.state().is_terminal() {
            self.close_entry(id);
        } else {
            e.window.set_confirm_open(true);
        }
    }

    fn close_entry(self: &Rc<Self>, id: u64) {
        let removed = {
            let mut entries = self.entries.borrow_mut();
            entries.iter().position(|e| e.id == id).map(|i| entries.remove(i))
        };
        if let Some(entry) = removed {
            entry.job.cancel(); // no-op once finished
            let _ = entry.window.hide();
        }
        self.pump();
        self.after_entry_gone();
    }

    fn after_entry_gone(self: &Rc<Self>) {
        if self.quit_pending.get() {
            self.request_quit();
        }
        if self.entries.borrow().is_empty() {
            self.timer.set_interval(Duration::from_millis(400));
        }
    }

    /// Brings every window forward. With nothing open, the settings window
    /// acts as the app's home so a launch is never invisible.
    fn show_all(self: &Rc<Self>) {
        let entries: Vec<_> = self.entries.borrow().clone();
        for e in &entries {
            bring_to_front(&e.window);
        }
        let settings_visible = self
            .settings_window
            .borrow()
            .as_ref()
            .map(|w| w.window().is_visible())
            .unwrap_or(false);
        if entries.is_empty() && !settings_visible {
            self.open_settings();
        } else if let Some(w) = self.settings_window.borrow().as_ref() {
            let _ = w.show();
        }
    }

    fn request_quit(self: &Rc<Self>) {
        let active = self.entries.borrow().iter().find(|e| !e.job.state().is_terminal()).cloned();
        match active {
            None => {
                let _ = slint::quit_event_loop();
            }
            Some(entry) => {
                // Ask before abandoning a running transfer.
                self.quit_pending.set(true);
                bring_to_front(&entry.window);
                entry.window.set_confirm_open(true);
            }
        }
    }

    // ------------------------------------------------------------ progress

    fn ensure_timer(self: &Rc<Self>) {
        self.timer.start(TimerMode::Repeated, Duration::from_millis(100), || {
            with_app(|a| a.tick())
        });
    }

    fn tick(self: &Rc<Self>) {
        let commands = self.tray.borrow().as_ref().map(|t| t.poll()).unwrap_or_default();
        for cmd in commands {
            match cmd {
                TrayCommand::Show => self.show_all(),
                TrayCommand::Settings => self.open_settings(),
                TrayCommand::PauseAll => {
                    for e in self.entries.borrow().iter() {
                        e.job.pause();
                    }
                }
                TrayCommand::ResumeAll => {
                    for e in self.entries.borrow().iter() {
                        e.job.resume();
                    }
                }
                TrayCommand::Quit => self.request_quit(),
            }
        }

        if self.last_theme_check.get().elapsed() >= Duration::from_secs(2) {
            self.last_theme_check.set(Instant::now());
            if self.settings.borrow().theme == ThemeMode::System
                && platform::system_prefers_dark() != self.dark.get()
            {
                self.apply_theme();
            }
        }

        let entries: Vec<_> = self.entries.borrow().clone();
        if entries.is_empty() {
            self.timer.set_interval(Duration::from_millis(400));
            return;
        }
        if self.last_resources.get().elapsed() >= Duration::from_secs(1) {
            self.last_resources.set(Instant::now());
            if entries.iter().any(|e| e.window.get_details_open()) {
                *self.resources.borrow_mut() = self.monitor.borrow_mut().sample();
            }
        }
        for entry in &entries {
            self.refresh(entry);
        }
    }

    fn refresh_by_id(&self, id: u64) {
        if let Some(e) = self.entry(id) {
            self.refresh(&e);
        }
    }

    fn refresh(&self, entry: &Entry) {
        let limit = if entry.window.get_list_expanded() { 8 } else { 3 };
        let snapshot = entry.job.snapshot(limit, 4);
        let vm = view::build(&snapshot, &self.resources.borrow());
        bridge::apply(&entry.window, &entry.models, &vm);
    }

    fn on_finished(self: &Rc<Self>, id: u64, state: JobState) {
        let Some(entry) = self.entry(id) else { return };
        if entry.done_handled.replace(true) {
            return;
        }
        self.refresh(&entry);
        let snapshot = entry.job.snapshot(3, 0);
        let vm = view::build(&snapshot, "");
        let settings = self.settings.borrow().clone();

        match state {
            JobState::Finished => {
                if settings.notifications {
                    platform::notify(
                        &vm.title,
                        &format!("{} · {}", format::bytes(snapshot.total_bytes), vm.eta),
                    );
                }
                if settings.auto_close {
                    slint::Timer::single_shot(Duration::from_millis(1500), move || {
                        with_app(|a| a.close_entry(id))
                    });
                }
            }
            JobState::FinishedWithErrors => {
                if settings.notifications {
                    platform::notify(&vm.title, "Open Rustopy to review or retry the failed files.");
                }
                bring_to_front(&entry.window);
            }
            JobState::Cancelled => self.close_entry(id),
            _ => {}
        }
        self.pump();
        if self.quit_pending.get() {
            self.request_quit();
        }
    }

    // ------------------------------------------------------------ conflicts

    fn show_conflict(&self, id: u64, conflict: Conflict) {
        let Some(e) = self.entry(id) else { return };
        let w = &e.window;
        let name = conflict
            .incoming
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        w.set_conflict_name(name.as_str().into());
        w.set_conflict_existing(describe(&conflict.existing).as_str().into());
        w.set_conflict_incoming(describe(&conflict.incoming).as_str().into());
        w.set_conflict_hint(
            if conflict.looks_identical {
                "These files look identical (same size and date)."
            } else {
                ""
            }
            .into(),
        );
        w.set_conflict_compare_text("".into());
        w.set_conflict_comparing(false);
        w.set_rename_text(name.as_str().into());
        w.set_conflict_open(true);
        *e.conflict.borrow_mut() = Some(conflict);
        bring_to_front(w);
    }

    fn conflict_chosen(&self, id: u64, action: i32, apply_to_all: bool, name: String) {
        let Some(e) = self.entry(id) else { return };
        let resolution = match action {
            0 => Resolution::Replace,
            1 => Resolution::Skip,
            2 => Resolution::KeepBoth,
            _ if name.trim().is_empty() => Resolution::KeepBoth,
            _ => Resolution::Rename(name.trim().to_string()),
        };
        if let Some(tx) = e.slot.lock().expect("conflict slot poisoned").take() {
            let _ = tx.send(Decision { resolution, apply_to_all });
        }
        e.window.set_conflict_open(false);
        *e.conflict.borrow_mut() = None;
    }

    fn compare(&self, id: u64) {
        let Some(e) = self.entry(id) else { return };
        let Some(conflict) = e.conflict.borrow().clone() else { return };
        e.window.set_conflict_comparing(true);
        let weak = e.window.as_weak();
        std::thread::spawn(move || {
            let text = match compare_files(&conflict.incoming.path, &conflict.existing.path, None) {
                Ok(c) if c.identical => "The contents are identical.".to_string(),
                Ok(c) if c.size_a != c.size_b => format!(
                    "The contents differ ({} vs {}).",
                    format::bytes(c.size_a),
                    format::bytes(c.size_b)
                ),
                Ok(_) => "Same size, but the contents differ.".to_string(),
                Err(_) => "Could not compare the files.".to_string(),
            };
            let _ = weak.upgrade_in_event_loop(move |w| {
                w.set_conflict_comparing(false);
                w.set_conflict_compare_text(text.as_str().into());
            });
        });
    }

    // ------------------------------------------------------------ settings

    fn apply_theme(&self) {
        let dark = match self.settings.borrow().theme {
            ThemeMode::System => platform::system_prefers_dark(),
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
        };
        self.dark.set(dark);
        for e in self.entries.borrow().iter() {
            e.window.global::<Theme>().set_dark(dark);
        }
        if let Some(w) = self.settings_window.borrow().as_ref() {
            w.global::<Theme>().set_dark(dark);
        }
    }

    /// Brings Explorer integration in line with the settings.
    fn apply_integration(&self) {
        let (context_menu, intercept, replace) = {
            let s = self.settings.borrow();
            (s.context_menu, s.intercept_explorer, s.replace_explorer)
        };
        platform::set_replace_flag(replace);
        if context_menu != platform::context_menu_installed() {
            if let Err(e) = platform::set_context_menu(context_menu) {
                tracing::error!(error = %e, "could not update the Explorer context menu");
            }
        }
        let running = self.explorer.borrow().is_some();
        if intercept && !running {
            *self.explorer.borrow_mut() = explorer::start(|paste| {
                let request = Request::Transfer {
                    kind: paste.files.kind,
                    dest: paste.dest,
                    sources: paste.files.paths,
                };
                let _ = slint::invoke_from_event_loop(move || with_app(|a| a.handle(request)));
            });
        } else if !intercept && running {
            *self.explorer.borrow_mut() = None;
        }
    }

    fn open_settings(self: &Rc<Self>) {
        if self.settings_window.borrow().is_none() {
            let window = match SettingsWindow::new() {
                Ok(w) => w,
                Err(e) => {
                    tracing::error!(error = %e, "could not create the settings window");
                    return;
                }
            };
            window.on_changed(move || with_app(|a| a.settings_changed()));
            let weak_diag = window.as_weak();
            window.on_diagnostics_refresh(move || {
                if let Some(w) = weak_diag.upgrade() {
                    w.set_diagnostics_text(platform::integration_report().as_str().into());
                }
            });
            window.on_open_logs_clicked(|| platform::open_folder(&crate::settings::log_dir()));
            let weak = window.as_weak();
            window.on_close_clicked(move || {
                if let Some(w) = weak.upgrade() {
                    let _ = w.hide();
                }
            });
            *self.settings_window.borrow_mut() = Some(window);
        }

        let guard = self.settings_window.borrow();
        let w = guard.as_ref().expect("settings window exists");
        let s = self.settings.borrow();
        w.global::<Theme>().set_dark(self.dark.get());
        w.set_auto_close(s.auto_close);
        w.set_notifications(s.notifications);
        w.set_autostart(s.autostart);
        w.set_diagnostics_text(platform::integration_report().as_str().into());
        w.set_replace_explorer(s.replace_explorer);
        w.set_context_menu(s.context_menu);
        w.set_intercept_explorer(s.intercept_explorer);
        w.set_skip_duplicates(s.skip_duplicates);
        w.set_hash_duplicates(s.hash_duplicates);
        w.set_verify(s.verify);
        w.set_theme_index(s.theme.index());
        w.set_concurrency_index(s.concurrency.index());
        w.set_conflict_index(CONFLICT_CHOICES.iter().position(|c| *c == s.conflict).unwrap_or(0) as i32);
        w.set_retries_index(RETRY_CHOICES.iter().position(|r| *r == s.retries).unwrap_or(2) as i32);
        let _ = w.show();
        platform::style_window(w.window());
    }

    fn settings_changed(&self) {
        let updated = {
            let guard = self.settings_window.borrow();
            let Some(w) = guard.as_ref() else { return };
            let mut s = self.settings.borrow().clone();
            s.auto_close = w.get_auto_close();
            s.notifications = w.get_notifications();
            s.autostart = w.get_autostart();
            s.replace_explorer = w.get_replace_explorer();
            s.context_menu = w.get_context_menu();
            s.intercept_explorer = w.get_intercept_explorer();
            s.skip_duplicates = w.get_skip_duplicates();
            s.hash_duplicates = w.get_hash_duplicates();
            s.verify = w.get_verify();
            s.theme = ThemeMode::from_index(w.get_theme_index());
            s.concurrency = Concurrency::from_index(w.get_concurrency_index());
            s.conflict = CONFLICT_CHOICES
                .get(w.get_conflict_index().max(0) as usize)
                .copied()
                .unwrap_or_default();
            s.retries = RETRY_CHOICES.get(w.get_retries_index().max(0) as usize).copied().unwrap_or(3);
            s
        };

        let autostart_changed = updated.autostart != self.settings.borrow().autostart;
        *self.settings.borrow_mut() = updated.clone();
        updated.save();
        if autostart_changed {
            if let Err(e) = platform::set_autostart(updated.autostart) {
                tracing::error!(error = %e, "could not change the autostart entry");
            }
        }
        self.apply_theme();
        self.apply_integration();
        self.pump(); // a higher concurrency limit may release queued jobs
    }
}

/// Runs the application until it is quit.
/// `open_home`: show the settings window at start (a manual launch).
pub fn run(initial: Option<Request>, open_home: bool) -> Result<(), slint::PlatformError> {
    platform::register_app_id();
    let app = Rc::new(App::new(Settings::load()));
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    app.apply_theme();
    app.apply_integration();

    let listening = crate::ipc::listen(|request| {
        let _ = slint::invoke_from_event_loop(move || with_app(|a| a.handle(request)));
    });
    if let Err(e) = listening {
        // Someone else became the instance a moment ago: hand the request over.
        tracing::warn!(error = %e, "could not listen for other instances");
        if let Some(request) = initial {
            let _ = crate::ipc::send(&request);
        }
        return Ok(());
    }

    *app.tray.borrow_mut() = Tray::create();
    tracing::info!(tray = app.tray.borrow().is_some(), "Rustopy started");
    // Without a tray icon there would be nothing to see at all.
    if open_home || app.tray.borrow().is_none() {
        app.open_settings();
    }
    app.timer.start(TimerMode::Repeated, Duration::from_millis(400), || with_app(|a| a.tick()));
    if let Some(request) = initial {
        app.handle(request);
    }
    slint::run_event_loop_until_quit()?;

    app.settings.borrow().save();
    Ok(())
}
