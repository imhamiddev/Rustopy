//! The transfer job: a live, pausable queue of files processed by a worker pool.
//!
//! A [`Job`] owns every file of one transfer (one destination). Sources can be
//! added while it runs. Workers pull items from the queue, resolve conflicts,
//! copy through a temporary `.rustopy-part` file (so a half-written file never
//! looks complete), retry transient errors and carry on past files that fail.
//! The UI observes progress by polling [`Job::snapshot`].

use crate::control::Control;
use crate::copy::{copy_file, CopyError, CopyParams};
use crate::fsutil;
use crate::hash;
use crate::media::MediaKind;
use crate::scan::{scan_tree, ScanEntry, ScanEvent};
use crate::speed::SpeedMeter;
use crate::tuning::{choose_profile, detect_drive, DriveKind, Profile, Workload};
use crate::types::*;
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const PART_SUFFIX: &str = ".rustopy-part";
const SCAN_BATCH: usize = 64;

// ---------------------------------------------------------------- public API

/// Per-job settings.
#[derive(Clone, Debug)]
pub struct JobConfig {
    pub kind: JobKind,
    pub dest: PathBuf,
    pub conflict: ConflictPolicy,
    /// Automatic retries per file before it is reported as failed.
    pub retries: u32,
    /// Skip files that already exist at the destination with the same size
    /// and modification time without asking.
    pub skip_duplicates: bool,
    /// Also treat same-size files with identical content (BLAKE3) as duplicates.
    pub hash_duplicates: bool,
    /// Re-read and hash every copied file before declaring it done.
    pub verify: bool,
    /// Bypass hardware detection (tests, power users).
    pub profile_override: Option<Profile>,
}

impl JobConfig {
    pub fn new(kind: JobKind, dest: impl Into<PathBuf>) -> Self {
        Self {
            kind,
            dest: dest.into(),
            conflict: ConflictPolicy::Ask,
            retries: 3,
            skip_duplicates: true,
            hash_duplicates: false,
            verify: false,
            profile_override: None,
        }
    }
}

/// Notifications for logging and for reacting to completion.
#[derive(Clone, Debug)]
pub enum Event {
    Started,
    ItemFailed { src: PathBuf, error: String },
    Finished(JobState),
}

/// What the engine needs from its host.
pub trait Callbacks: Send + Sync + 'static {
    /// Called on a worker thread when a destination file exists and the
    /// policy is [`ConflictPolicy::Ask`]. May block while the user decides;
    /// implementations should return promptly once `ctl` is cancelled.
    fn conflict(&self, conflict: &Conflict, ctl: &Control) -> Decision;

    fn event(&self, _event: &Event) {}
}

#[derive(Debug, thiserror::Error)]
pub enum AddError {
    #[error("this transfer has already finished")]
    Finished,
    #[error("cannot transfer a folder into itself: {0}")]
    DestinationInsideSource(PathBuf),
    #[error("{0} has no name (drive roots cannot be transferred)")]
    NoName(PathBuf),
}

#[derive(Clone, Debug)]
pub struct RowSnapshot {
    pub name: String,
    pub src: PathBuf,
    pub dst: PathBuf,
    pub media: MediaKind,
    pub size: u64,
    pub copied: u64,
    pub state: ItemState,
    pub error: Option<String>,
}

/// What the tuner decided, for the details panel.
#[derive(Clone, Copy, Debug)]
pub struct EngineInfo {
    pub src: DriveKind,
    pub dst: DriveKind,
    pub profile: Profile,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub kind: JobKind,
    pub dest: PathBuf,
    pub source_dir: Option<PathBuf>,
    pub state: JobState,
    pub scanning: bool,
    pub total_items: u64,
    pub done_items: u64,
    pub skipped_items: u64,
    pub failed_items: u64,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub speed: f64,
    pub peak_speed: f64,
    pub avg_speed: f64,
    pub eta: Option<Duration>,
    /// Media kind of the file currently being transferred (drives the bar colour).
    pub media: MediaKind,
    pub rows: Vec<RowSnapshot>,
    pub failed: Vec<RowSnapshot>,
    pub history: Vec<f32>,
    pub started: Option<SystemTime>,
    pub finished: Option<SystemTime>,
    pub elapsed: Duration,
    pub engine: Option<EngineInfo>,
}

impl Snapshot {
    pub fn percent(&self) -> f64 {
        if self.total_bytes == 0 {
            if self.total_items > 0 && self.remaining_items() == 0 { 1.0 } else { 0.0 }
        } else {
            (self.done_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0)
        }
    }

    /// Items not yet finished one way or another.
    pub fn remaining_items(&self) -> u64 {
        self.total_items.saturating_sub(self.done_items + self.skipped_items + self.failed_items)
    }
}

/// Handle to a transfer job. Cheap to clone.
#[derive(Clone)]
pub struct Job {
    inner: Arc<Inner>,
}

impl Job {
    pub fn new(cfg: JobConfig, cb: Arc<dyn Callbacks>) -> Self {
        Job { inner: Arc::new(Inner::new(cfg, cb)) }
    }

    pub fn config(&self) -> &JobConfig {
        &self.inner.cfg
    }

    /// Pause/cancel switch, e.g. for UI code that waits on the user.
    pub fn control(&self) -> &Control {
        &self.inner.ctl
    }

    pub fn state(&self) -> JobState {
        self.inner.shared.lock().state
    }

    /// Adds files or folders. Works before and after [`Job::start`]; fails
    /// once the job has finished.
    pub fn add_sources(&self, sources: Vec<PathBuf>) -> Result<(), AddError> {
        let inner = &self.inner;
        for src in &sources {
            if src.file_name().is_none() {
                return Err(AddError::NoName(src.clone()));
            }
            if src.is_dir() && dest_inside(&inner.cfg.dest, src) {
                return Err(AddError::DestinationInsideSource(src.clone()));
            }
        }
        let mut g = inner.shared.lock();
        if g.state.is_terminal() {
            return Err(AddError::Finished);
        }
        if g.source_dir.is_none() {
            g.source_dir = sources.first().and_then(|s| s.parent()).map(Path::to_path_buf);
        }
        if g.state == JobState::Queued {
            g.pending_sources.extend(sources);
        } else {
            g.scanning += 1;
            spawn_scan(inner.clone(), sources);
        }
        Ok(())
    }

    /// Leaves the queue and starts working. No-op unless the job is queued.
    pub fn start(&self) {
        let inner = &self.inner;
        let mut g = inner.shared.lock();
        if g.state != JobState::Queued {
            return;
        }
        g.state = JobState::Running;
        g.started_at = Some(SystemTime::now());
        g.started_instant = Some(Instant::now());
        g.meter = SpeedMeter::new(Instant::now(), 0);
        g.run_alive = true;
        let sources = std::mem::take(&mut g.pending_sources);
        if !sources.is_empty() {
            g.scanning += 1;
            spawn_scan(inner.clone(), sources);
        }
        drop(g);
        inner.cb.event(&Event::Started);
        spawn_run(inner.clone());
    }

    pub fn pause(&self) {
        let mut g = self.inner.shared.lock();
        if g.state == JobState::Running {
            g.state = JobState::Paused;
            self.inner.ctl.pause();
        }
    }

    pub fn resume(&self) {
        let mut g = self.inner.shared.lock();
        if g.state == JobState::Paused {
            g.state = JobState::Running;
            self.inner.ctl.resume();
            self.inner.cv.notify_all();
        }
    }

    pub fn cancel(&self) {
        let inner = &self.inner;
        let mut g = inner.shared.lock();
        if g.state.is_terminal() {
            return;
        }
        inner.ctl.cancel();
        if g.state == JobState::Queued {
            g.state = JobState::Cancelled;
            g.finished_at = Some(SystemTime::now());
            drop(g);
            inner.cb.event(&Event::Finished(JobState::Cancelled));
        }
        inner.cv.notify_all();
    }

    /// Re-queues every failed file. Returns how many were queued. Reopens a
    /// job that already finished with errors.
    pub fn retry_failed(&self) -> usize {
        let inner = &self.inner;
        let mut g = inner.shared.lock();
        if g.state == JobState::Cancelled || g.state == JobState::Queued {
            return 0;
        }
        let failed = std::mem::take(&mut g.failed);
        let mut keep = Vec::new();
        let mut queued = 0;
        for idx in failed {
            let item = g.items[idx].clone();
            if item.placeholder {
                keep.push(idx);
                continue;
            }
            // The failed attempt had been counted as fully processed: undo that.
            inner.done_bytes.fetch_sub(item.size.min(inner.done_bytes.load(Ordering::Relaxed)), Ordering::Relaxed);
            item.copied.store(0, Ordering::Relaxed);
            *item.error.lock() = None;
            item.set_state(ItemState::Pending);
            inner.n_failed.fetch_sub(1, Ordering::Relaxed);
            g.lead = g.lead.min(idx);
            g.retry.push_back(idx);
            queued += 1;
        }
        g.failed = keep;
        if queued > 0 && !g.run_alive {
            g.run_alive = true;
            g.state = JobState::Running;
            g.finished = false;
            g.finished_at = None;
            g.finished_instant = None;
            let bytes = inner.io_bytes.load(Ordering::Relaxed);
            g.meter = SpeedMeter::new(Instant::now(), bytes);
            spawn_run(inner.clone());
        }
        inner.cv.notify_all();
        queued
    }

    /// Point-in-time view for the UI. `row_limit` bounds the file list,
    /// `failed_limit` the list of failures.
    pub fn snapshot(&self, row_limit: usize, failed_limit: usize) -> Snapshot {
        let inner = &self.inner;
        let mut g = inner.shared.lock();

        while g.lead < g.items.len()
            && matches!(g.items[g.lead].state(), ItemState::Done | ItemState::Skipped | ItemState::Failed)
        {
            g.lead += 1;
        }

        let len = g.items.len();
        let start = if g.lead >= len { len.saturating_sub(row_limit) } else { g.lead.saturating_sub(1) };
        let rows: Vec<RowSnapshot> = g.items[start..].iter().take(row_limit).map(|i| i.row()).collect();
        let failed: Vec<RowSnapshot> = g.failed.iter().take(failed_limit).map(|&i| g.items[i].row()).collect();

        let media = g.items[g.lead.min(len)..]
            .iter()
            .take(64)
            .find(|i| i.state() == ItemState::Active)
            .map(|i| i.media)
            .or_else(|| rows.first().map(|r| r.media))
            .unwrap_or_default();

        let now = Instant::now();
        let elapsed = match (g.started_instant, g.finished_instant) {
            (Some(s), Some(f)) => f.saturating_duration_since(s),
            (Some(s), None) => now.saturating_duration_since(s),
            _ => Duration::ZERO,
        };
        let total_bytes = inner.total_bytes.load(Ordering::Relaxed);
        let done_bytes = inner.done_bytes.load(Ordering::Relaxed);
        let io_bytes = inner.io_bytes.load(Ordering::Relaxed);
        let secs = elapsed.as_secs_f64();

        Snapshot {
            kind: inner.cfg.kind,
            dest: inner.cfg.dest.clone(),
            source_dir: g.source_dir.clone(),
            state: g.state,
            scanning: g.scanning > 0 || !g.pending_sources.is_empty(),
            total_items: inner.n_items.load(Ordering::Relaxed),
            done_items: inner.n_done.load(Ordering::Relaxed),
            skipped_items: inner.n_skipped.load(Ordering::Relaxed),
            failed_items: inner.n_failed.load(Ordering::Relaxed),
            total_bytes,
            done_bytes,
            speed: g.meter.speed(),
            peak_speed: g.meter.peak(),
            avg_speed: if secs > 0.5 { io_bytes as f64 / secs } else { 0.0 },
            eta: g.meter.eta(total_bytes.saturating_sub(done_bytes)),
            media,
            rows,
            failed,
            history: g.meter.history(),
            started: g.started_at,
            finished: g.finished_at,
            elapsed,
            engine: g.engine,
        }
    }
}

// ------------------------------------------------------------------ internals

struct Item {
    index: usize,
    src: PathBuf,
    dst: PathBuf,
    size: u64,
    media: MediaKind,
    /// A failure record that is not a retryable file (unreadable folder, ...).
    placeholder: bool,
    state: AtomicU8,
    copied: AtomicU64,
    error: Mutex<Option<String>>,
}

impl Item {
    fn new(index: usize, entry: ScanEntry) -> Self {
        Item {
            index,
            media: MediaKind::from_path(&entry.src),
            src: entry.src,
            dst: entry.dst,
            size: entry.size,
            placeholder: false,
            state: AtomicU8::new(0),
            copied: AtomicU64::new(0),
            error: Mutex::new(None),
        }
    }

    fn state(&self) -> ItemState {
        match self.state.load(Ordering::Relaxed) {
            0 => ItemState::Pending,
            1 => ItemState::Active,
            2 => ItemState::Done,
            3 => ItemState::Failed,
            _ => ItemState::Skipped,
        }
    }

    fn set_state(&self, s: ItemState) {
        let v = match s {
            ItemState::Pending => 0,
            ItemState::Active => 1,
            ItemState::Done => 2,
            ItemState::Failed => 3,
            ItemState::Skipped => 4,
        };
        self.state.store(v, Ordering::Relaxed);
    }

    fn row(&self) -> RowSnapshot {
        RowSnapshot {
            name: self.src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| self.src.to_string_lossy().into_owned()),
            src: self.src.clone(),
            dst: self.dst.clone(),
            media: self.media,
            size: self.size,
            copied: self.copied.load(Ordering::Relaxed),
            state: self.state(),
            error: self.error.lock().clone(),
        }
    }
}

struct Shared {
    state: JobState,
    items: Vec<Arc<Item>>,
    /// Next never-started item.
    next: usize,
    /// Items to run again (retries), served before `next`.
    retry: VecDeque<usize>,
    /// Every item before this index is finished (snapshot optimisation).
    lead: usize,
    failed: Vec<usize>,
    pending_sources: Vec<PathBuf>,
    source_dir: Option<PathBuf>,
    scanning: usize,
    active: usize,
    /// Workers should exit: nothing left to do.
    finished: bool,
    /// The coordinator thread is alive.
    run_alive: bool,
    prune: Vec<PathBuf>,
    sticky: Option<Resolution>,
    meter: SpeedMeter,
    engine: Option<EngineInfo>,
    started_at: Option<SystemTime>,
    started_instant: Option<Instant>,
    finished_at: Option<SystemTime>,
    finished_instant: Option<Instant>,
}

struct Inner {
    cfg: JobConfig,
    cb: Arc<dyn Callbacks>,
    ctl: Control,
    shared: Mutex<Shared>,
    cv: Condvar,
    /// Serialises conflict prompts so "apply to all" is honoured by later ones.
    conflict_gate: Mutex<()>,
    total_bytes: AtomicU64,
    /// Progress: bytes transferred plus bytes of skipped/failed items.
    done_bytes: AtomicU64,
    /// Bytes actually moved (monotonic, feeds the speed meter).
    io_bytes: AtomicU64,
    n_items: AtomicU64,
    n_done: AtomicU64,
    n_skipped: AtomicU64,
    n_failed: AtomicU64,
}

enum Outcome {
    Done,
    Skipped,
    Failed(String),
    Cancelled,
}

enum Plan {
    Write(PathBuf),
    Skip,
}

impl Inner {
    fn new(cfg: JobConfig, cb: Arc<dyn Callbacks>) -> Self {
        Inner {
            cfg,
            cb,
            ctl: Control::new(),
            shared: Mutex::new(Shared {
                state: JobState::Queued,
                items: Vec::new(),
                next: 0,
                retry: VecDeque::new(),
                lead: 0,
                failed: Vec::new(),
                pending_sources: Vec::new(),
                source_dir: None,
                scanning: 0,
                active: 0,
                finished: false,
                run_alive: false,
                prune: Vec::new(),
                sticky: None,
                meter: SpeedMeter::new(Instant::now(), 0),
                engine: None,
                started_at: None,
                started_instant: None,
                finished_at: None,
                finished_instant: None,
            }),
            cv: Condvar::new(),
            conflict_gate: Mutex::new(()),
            total_bytes: AtomicU64::new(0),
            done_bytes: AtomicU64::new(0),
            io_bytes: AtomicU64::new(0),
            n_items: AtomicU64::new(0),
            n_done: AtomicU64::new(0),
            n_skipped: AtomicU64::new(0),
            n_failed: AtomicU64::new(0),
        }
    }

    // ---- queue ----------------------------------------------------------

    /// Blocks until there is an item to work on; `None` means "exit".
    fn next_item(&self) -> Option<Arc<Item>> {
        let mut g = self.shared.lock();
        loop {
            if g.finished || self.ctl.is_cancelled() {
                return None;
            }
            if self.ctl.is_paused() {
                self.cv.wait_for(&mut g, Duration::from_millis(50));
                continue;
            }
            let idx = loop {
                if let Some(i) = g.retry.pop_front() {
                    break Some(i);
                }
                if g.next < g.items.len() {
                    let i = g.next;
                    g.next += 1;
                    // Instant renames and scan failures are recorded already finished.
                    if g.items[i].state() != ItemState::Pending {
                        continue;
                    }
                    break Some(i);
                }
                break None;
            };
            if let Some(i) = idx {
                let item = g.items[i].clone();
                item.set_state(ItemState::Active);
                g.active += 1;
                return Some(item);
            }
            if g.scanning == 0 && g.active == 0 {
                g.finished = true;
                self.cv.notify_all();
                return None;
            }
            self.cv.wait_for(&mut g, Duration::from_millis(100));
        }
    }

    fn item_finished(&self) {
        let mut g = self.shared.lock();
        g.active -= 1;
        self.cv.notify_all();
    }

    fn push_items(&self, entries: &mut Vec<ScanEntry>) {
        if entries.is_empty() {
            return;
        }
        let mut g = self.shared.lock();
        for entry in entries.drain(..) {
            let item = Arc::new(Item::new(g.items.len(), entry));
            self.total_bytes.fetch_add(item.size, Ordering::Relaxed);
            self.n_items.fetch_add(1, Ordering::Relaxed);
            g.items.push(item);
        }
        self.cv.notify_all();
    }

    /// Records something that already succeeded (instant same-volume move).
    fn push_done(&self, entry: ScanEntry) {
        let mut g = self.shared.lock();
        let item = Arc::new(Item::new(g.items.len(), entry));
        item.set_state(ItemState::Done);
        item.copied.store(item.size, Ordering::Relaxed);
        self.total_bytes.fetch_add(item.size, Ordering::Relaxed);
        self.done_bytes.fetch_add(item.size, Ordering::Relaxed);
        self.n_items.fetch_add(1, Ordering::Relaxed);
        self.n_done.fetch_add(1, Ordering::Relaxed);
        g.items.push(item);
    }

    /// Records a failure that has no file behind it (unreadable folder, ...).
    fn push_failure(&self, path: PathBuf, message: String) {
        {
            let mut g = self.shared.lock();
            let mut item = Item::new(
                g.items.len(),
                ScanEntry { src: path.clone(), dst: PathBuf::new(), is_dir: false, size: 0 },
            );
            item.placeholder = true;
            item.set_state(ItemState::Failed);
            *item.error.lock() = Some(message.clone());
            self.n_items.fetch_add(1, Ordering::Relaxed);
            self.n_failed.fetch_add(1, Ordering::Relaxed);
            let idx = g.items.len();
            g.items.push(Arc::new(item));
            g.failed.push(idx);
        }
        tracing::error!(path = %path.display(), error = %message, "transfer item failed");
        self.cb.event(&Event::ItemFailed { src: path, error: message });
    }

    // ---- per-item work ----------------------------------------------------

    fn process(&self, item: &Item, params: &CopyParams, scratch: &mut Vec<u8>) -> Outcome {
        if self.ctl.is_cancelled() {
            return Outcome::Cancelled;
        }
        let dst = match self.plan_destination(item) {
            Ok(Plan::Write(p)) => p,
            Ok(Plan::Skip) => return Outcome::Skipped,
            Err(msg) => return Outcome::Failed(msg),
        };

        if let Some(parent) = dst.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                return Outcome::Failed(format!("Could not create destination folder: {e}"));
            }
        }

        let tmp = temp_path(&dst);
        let mut attempt = 0u32;
        loop {
            // Start every attempt from zero progress for this item.
            let prev = item.copied.swap(0, Ordering::Relaxed);
            self.done_bytes.fetch_sub(prev.min(self.done_bytes.load(Ordering::Relaxed)), Ordering::Relaxed);

            let result = copy_file(&item.src, &tmp, params, &self.ctl, scratch, &|n| {
                item.copied.fetch_add(n, Ordering::Relaxed);
                self.done_bytes.fetch_add(n, Ordering::Relaxed);
                self.io_bytes.fetch_add(n, Ordering::Relaxed);
            });
            match result {
                Ok(_) => break,
                Err(CopyError::Cancelled) => {
                    let _ = fs::remove_file(&tmp);
                    return Outcome::Cancelled;
                }
                Err(e) => {
                    let _ = fs::remove_file(&tmp);
                    if e.is_retryable() && attempt < self.cfg.retries {
                        attempt += 1;
                        tracing::warn!(path = %item.src.display(), attempt, error = %e, "retrying file");
                        if !self.sleep_interruptible(Duration::from_millis(250 * (1 << attempt.min(4)))) {
                            return Outcome::Cancelled;
                        }
                        continue;
                    }
                    return Outcome::Failed(e.to_string());
                }
            }
        }

        if self.cfg.verify {
            match hash::compare_files(&item.src, &tmp, Some(&self.ctl)) {
                Ok(c) if c.identical => {}
                Ok(_) => {
                    let _ = fs::remove_file(&tmp);
                    return Outcome::Failed("Verification failed: copied data differs from the source".into());
                }
                Err(hash::HashError::Cancelled) => {
                    let _ = fs::remove_file(&tmp);
                    return Outcome::Cancelled;
                }
                Err(hash::HashError::Io(e)) => {
                    let _ = fs::remove_file(&tmp);
                    return Outcome::Failed(format!("Verification failed: {e}"));
                }
            }
        }

        if let Err(e) = commit(&tmp, &dst) {
            let _ = fs::remove_file(&tmp);
            return Outcome::Failed(format!("Could not finalize file: {e}"));
        }
        if let Ok(md) = fs::metadata(&item.src) {
            if md.permissions().readonly() {
                let _ = fs::set_permissions(&dst, md.permissions());
            }
        }

        if self.cfg.kind == JobKind::Move {
            if let Err(e) = fsutil::remove_file_force(&item.src) {
                return Outcome::Failed(format!("Copied, but the source could not be removed: {e}"));
            }
        }
        Outcome::Done
    }

    /// Decides where (or whether) an item gets written.
    fn plan_destination(&self, item: &Item) -> Result<Plan, String> {
        let mut dst = item.dst.clone();
        for _ in 0..16 {
            let Ok(md) = fs::symlink_metadata(&dst) else {
                return Ok(Plan::Write(dst));
            };
            if md.is_dir() {
                return Err("A folder with the same name already exists at the destination".into());
            }
            if fsutil::same_file(&item.src, &dst) {
                return Ok(match self.cfg.kind {
                    JobKind::Copy => Plan::Write(fsutil::unique_name(&dst)),
                    JobKind::Move => Plan::Skip,
                });
            }

            let src_md = fs::metadata(&item.src).map_err(|e| e.to_string())?;
            let incoming = FileInfo { path: item.src.clone(), size: src_md.len(), modified: src_md.modified().ok() };
            let existing = FileInfo { path: dst.clone(), size: md.len(), modified: md.modified().ok() };
            let looks_identical = incoming.size == existing.size && same_mtime(incoming.modified, existing.modified);

            if self.cfg.skip_duplicates && incoming.size == existing.size {
                if looks_identical {
                    return Ok(Plan::Skip);
                }
                if self.cfg.hash_duplicates {
                    if let Ok(c) = hash::compare_files(&item.src, &dst, Some(&self.ctl)) {
                        if c.identical {
                            return Ok(Plan::Skip);
                        }
                    }
                }
            }

            match self.decide(&Conflict { incoming, existing, looks_identical }) {
                Resolution::Replace => return Ok(Plan::Write(dst)),
                Resolution::Skip => return Ok(Plan::Skip),
                Resolution::KeepBoth => return Ok(Plan::Write(fsutil::unique_name(&dst))),
                Resolution::Rename(name) => {
                    let clean = Path::new(&name).file_name().map(|n| n.to_os_string());
                    match clean {
                        Some(n) if !n.is_empty() => dst = dst.with_file_name(n),
                        _ => return Ok(Plan::Write(fsutil::unique_name(&dst))),
                    }
                }
            }
        }
        Ok(Plan::Write(fsutil::unique_name(&dst)))
    }

    fn decide(&self, c: &Conflict) -> Resolution {
        match self.cfg.conflict {
            ConflictPolicy::Replace => return Resolution::Replace,
            ConflictPolicy::Skip => return Resolution::Skip,
            ConflictPolicy::KeepBoth => return Resolution::KeepBoth,
            ConflictPolicy::ReplaceIfNewer => {
                let newer = match (c.incoming.modified, c.existing.modified) {
                    (Some(a), Some(b)) => a > b,
                    _ => true,
                };
                return if newer { Resolution::Replace } else { Resolution::Skip };
            }
            ConflictPolicy::Ask => {}
        }
        let _gate = self.conflict_gate.lock();
        if let Some(r) = self.shared.lock().sticky.clone() {
            return r;
        }
        let decision = self.cb.conflict(c, &self.ctl);
        if decision.apply_to_all && !matches!(decision.resolution, Resolution::Rename(_)) {
            self.shared.lock().sticky = Some(decision.resolution.clone());
        }
        decision.resolution
    }

    fn sleep_interruptible(&self, total: Duration) -> bool {
        let deadline = Instant::now() + total;
        while Instant::now() < deadline {
            if self.ctl.checkpoint().is_err() {
                return false;
            }
            thread::sleep(Duration::from_millis(25));
        }
        true
    }

    fn settle(&self, item: &Item, outcome: Outcome) {
        match outcome {
            Outcome::Cancelled => {
                item.set_state(ItemState::Pending);
                return;
            }
            Outcome::Done => {
                self.top_up_progress(item);
                item.set_state(ItemState::Done);
                self.n_done.fetch_add(1, Ordering::Relaxed);
            }
            Outcome::Skipped => {
                self.top_up_progress(item);
                item.set_state(ItemState::Skipped);
                self.n_skipped.fetch_add(1, Ordering::Relaxed);
            }
            Outcome::Failed(message) => {
                self.top_up_progress(item);
                *item.error.lock() = Some(message.clone());
                item.set_state(ItemState::Failed);
                self.n_failed.fetch_add(1, Ordering::Relaxed);
                self.shared.lock().failed.push(item.index);
                tracing::error!(path = %item.src.display(), error = %message, "file failed");
                self.cb.event(&Event::ItemFailed { src: item.src.clone(), error: message });
            }
        }
    }

    /// Makes sure a finished item contributes exactly its size to progress.
    fn top_up_progress(&self, item: &Item) {
        let copied = item.copied.load(Ordering::Relaxed);
        if item.size >= copied {
            self.done_bytes.fetch_add(item.size - copied, Ordering::Relaxed);
        } else {
            let excess = (copied - item.size).min(self.done_bytes.load(Ordering::Relaxed));
            self.done_bytes.fetch_sub(excess, Ordering::Relaxed);
        }
    }
}

fn temp_path(dst: &Path) -> PathBuf {
    let mut name = dst.file_name().unwrap_or_default().to_os_string();
    name.push(PART_SUFFIX);
    dst.with_file_name(name)
}

/// Moves the finished temp file into place, replacing an existing file.
fn commit(tmp: &Path, dst: &Path) -> std::io::Result<()> {
    match fs::rename(tmp, dst) {
        Ok(()) => Ok(()),
        Err(first) => {
            if fsutil::exists(dst) {
                fsutil::remove_file_force(dst)?;
                fs::rename(tmp, dst)
            } else {
                Err(first)
            }
        }
    }
}

fn same_mtime(a: Option<SystemTime>, b: Option<SystemTime>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            let diff = a.duration_since(b).unwrap_or_else(|e| e.duration());
            // FAT stores timestamps with 2 s resolution.
            diff <= Duration::from_secs(2)
        }
        _ => false,
    }
}

/// `true` when `dest` is (or would be created inside) `src`.
fn dest_inside(dest: &Path, src: &Path) -> bool {
    let mut probe = dest.to_path_buf();
    while !probe.exists() {
        if !probe.pop() {
            return false;
        }
    }
    fsutil::is_inside(&probe, src)
}

// --------------------------------------------------------------------- threads

fn spawn_scan(inner: Arc<Inner>, sources: Vec<PathBuf>) {
    thread::Builder::new()
        .name("rustopy-scan".into())
        .spawn(move || {
            scan_sources(&inner, sources);
            let mut g = inner.shared.lock();
            g.scanning -= 1;
            inner.cv.notify_all();
        })
        .expect("failed to spawn scan thread");
}

fn scan_sources(inner: &Inner, sources: Vec<PathBuf>) {
    if let Err(e) = fs::create_dir_all(&inner.cfg.dest) {
        inner.push_failure(inner.cfg.dest.clone(), format!("Could not create destination folder: {e}"));
        return;
    }
    let mut batch: Vec<ScanEntry> = Vec::with_capacity(SCAN_BATCH);
    let cancelled = || inner.ctl.is_cancelled();

    for src in sources {
        if cancelled() {
            break;
        }
        let Some(name) = src.file_name() else {
            inner.push_failure(src.clone(), "Has no name (drive roots cannot be transferred)".into());
            continue;
        };
        let dst = inner.cfg.dest.join(name);

        // Same-volume move of something that is not at the destination yet:
        // a rename is instant, no need to walk or copy anything.
        if inner.cfg.kind == JobKind::Move && !fsutil::exists(&dst) && fs::rename(&src, &dst).is_ok() {
            let size = fs::metadata(&dst).map(|m| if m.is_file() { m.len() } else { 0 }).unwrap_or(0);
            inner.push_done(ScanEntry { src, dst, is_dir: false, size });
            continue;
        }

        scan_tree(&src, &dst, &cancelled, &mut |event| match event {
            ScanEvent::Entry(entry) if entry.is_dir => match fs::create_dir_all(&entry.dst) {
                Ok(()) => {
                    if inner.cfg.kind == JobKind::Move {
                        inner.shared.lock().prune.push(entry.src);
                    }
                }
                Err(e) => inner.push_failure(entry.src, format!("Could not create folder: {e}")),
            },
            ScanEvent::Entry(entry) => {
                batch.push(entry);
                if batch.len() >= SCAN_BATCH {
                    inner.push_items(&mut batch);
                }
            }
            ScanEvent::Error { path, error } => inner.push_failure(path, error.to_string()),
        });
        inner.push_items(&mut batch);
    }
    inner.push_items(&mut batch);
}

fn spawn_run(inner: Arc<Inner>) {
    thread::Builder::new()
        .name("rustopy-run".into())
        .spawn(move || run(inner))
        .expect("failed to spawn coordinator thread");
}

fn decide_engine(inner: &Inner) -> Profile {
    if let Some(info) = inner.shared.lock().engine {
        return info.profile;
    }
    if let Some(profile) = inner.cfg.profile_override {
        inner.shared.lock().engine =
            Some(EngineInfo { src: DriveKind::Unknown, dst: DriveKind::Unknown, profile });
        return profile;
    }
    // Give the scanner a moment so the tuner sees what kind of files we have.
    let deadline = Instant::now() + Duration::from_millis(150);
    let (first_src, workload) = {
        let mut g = inner.shared.lock();
        while g.scanning > 0 && g.items.len() < 512 && !inner.ctl.is_cancelled() {
            if inner.cv.wait_until(&mut g, deadline).timed_out() {
                break;
            }
        }
        let workload = Workload {
            files: g.items.len() as u64,
            bytes: g.items.iter().map(|i| i.size).sum(),
        };
        let first = g.items.first().map(|i| i.src.clone()).or_else(|| g.source_dir.clone());
        (first, workload)
    };

    let src_drive = first_src.as_deref().map(detect_drive).unwrap_or_else(crate::tuning::Drive::unknown);
    let dst_drive = detect_drive(&inner.cfg.dest);
    let cpus = thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let profile = inner
        .cfg
        .profile_override
        .unwrap_or_else(|| choose_profile(&src_drive, &dst_drive, workload, cpus));
    tracing::info!(?src_drive.kind, ?dst_drive.kind, ?profile, "transfer engine configured");
    inner.shared.lock().engine = Some(EngineInfo { src: src_drive.kind, dst: dst_drive.kind, profile });
    profile
}

fn run(inner: Arc<Inner>) {
    let profile = decide_engine(&inner);
    let params = profile.copy_params();

    let stop_ticker = Arc::new(AtomicBool::new(false));
    let ticker = {
        let inner = inner.clone();
        let stop = stop_ticker.clone();
        thread::Builder::new().name("rustopy-meter".into()).spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                for _ in 0..5 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                let paused = inner.ctl.is_paused();
                let bytes = inner.io_bytes.load(Ordering::Relaxed);
                inner.shared.lock().meter.tick(Instant::now(), bytes, paused);
            }
        })
        .expect("failed to spawn meter thread")
    };

    loop {
        let workers: Vec<_> = (0..profile.workers.max(1))
            .map(|n| {
                let inner = inner.clone();
                thread::Builder::new()
                    .name(format!("rustopy-worker-{n}"))
                    .spawn(move || {
                        let mut scratch = Vec::new();
                        while let Some(item) = inner.next_item() {
                            let outcome = inner.process(&item, &params, &mut scratch);
                            inner.settle(&item, outcome);
                            inner.item_finished();
                        }
                    })
                    .expect("failed to spawn worker thread")
            })
            .collect();
        for w in workers {
            let _ = w.join();
        }

        // Work may have been added in the instant between "all done" and now.
        let mut g = inner.shared.lock();
        let more = !g.retry.is_empty() || g.next < g.items.len() || g.scanning > 0;
        if more && !inner.ctl.is_cancelled() {
            g.finished = false;
            continue;
        }
        break;
    }

    stop_ticker.store(true, Ordering::Relaxed);
    let _ = ticker.join();

    let cancelled = inner.ctl.is_cancelled();
    let failures = inner.n_failed.load(Ordering::Relaxed);
    if !cancelled && inner.cfg.kind == JobKind::Move {
        let mut dirs = std::mem::take(&mut inner.shared.lock().prune);
        dirs.reverse(); // children before parents
        for dir in dirs {
            let _ = fs::remove_dir(dir); // only succeeds when empty
        }
    }

    let final_state = {
        let mut g = inner.shared.lock();
        let bytes = inner.io_bytes.load(Ordering::Relaxed);
        g.meter.tick(Instant::now(), bytes, true);
        let state = if cancelled {
            JobState::Cancelled
        } else if failures > 0 {
            JobState::FinishedWithErrors
        } else {
            JobState::Finished
        };
        g.state = state;
        g.finished = true;
        g.run_alive = false;
        g.finished_at = Some(SystemTime::now());
        g.finished_instant = Some(Instant::now());
        inner.cv.notify_all();
        state
    };
    inner.cb.event(&Event::Finished(final_state));
}
