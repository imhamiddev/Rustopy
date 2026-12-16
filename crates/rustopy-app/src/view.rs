//! Turns an engine [`Snapshot`] into the strings, colours and rows the UI
//! shows. Pure data in, pure data out, so it is unit-tested without a window.

use crate::format;
use rustopy_core::tuning::DriveKind;
use rustopy_core::{ItemState, JobKind, JobState, MediaKind, RowSnapshot, Snapshot};
use std::time::SystemTime;

pub type Rgb = (u8, u8, u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Queued,
    Running,
    Paused,
    Done,
    DoneWithErrors,
    Cancelled,
}

impl Phase {
    pub fn of(state: JobState) -> Phase {
        match state {
            JobState::Queued => Phase::Queued,
            JobState::Running => Phase::Running,
            JobState::Paused => Phase::Paused,
            JobState::Finished => Phase::Done,
            JobState::FinishedWithErrors => Phase::DoneWithErrors,
            JobState::Cancelled => Phase::Cancelled,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Phase::Queued | Phase::Running | Phase::Paused)
    }
}

/// Gradient pair for a media kind: images yellow, audio blue, and so on.
pub fn media_colors(kind: MediaKind) -> (Rgb, Rgb) {
    match kind {
        MediaKind::Image => ((0xFB, 0xBF, 0x24), (0xF5, 0x9E, 0x0B)),
        MediaKind::Audio => ((0x4C, 0x8D, 0xF6), (0x2F, 0x6F, 0xEA)),
        MediaKind::Video => ((0xA7, 0x8B, 0xFA), (0x7C, 0x3A, 0xED)),
        MediaKind::Document => ((0x2D, 0xD4, 0xBF), (0x0D, 0x94, 0x88)),
        MediaKind::Archive => ((0xFB, 0x92, 0x3C), (0xEA, 0x58, 0x0C)),
        MediaKind::Code => ((0x4A, 0xDE, 0x80), (0x16, 0xA3, 0x4A)),
        MediaKind::Folder => ((0xFC, 0xD3, 0x4D), (0xD9, 0x77, 0x06)),
        MediaKind::Other => ((0x94, 0xA3, 0xB8), (0x64, 0x74, 0x8B)),
    }
}

/// Colours of the header tile and bar for a phase.
pub fn accent_for(phase: Phase, media: MediaKind) -> (Rgb, Rgb) {
    match phase {
        Phase::Done => ((0x34, 0xD3, 0x99), (0x10, 0xB9, 0x81)),
        Phase::DoneWithErrors => ((0xFB, 0xBF, 0x24), (0xF5, 0x9E, 0x0B)),
        Phase::Cancelled => ((0x94, 0xA3, 0xB8), (0x64, 0x74, 0x8B)),
        _ => media_colors(media),
    }
}

pub fn chip_color(phase: Phase) -> Rgb {
    match phase {
        Phase::Queued => (0x94, 0xA3, 0xB8),
        Phase::Running => (0x4C, 0x8D, 0xF6),
        Phase::Paused => (0xFB, 0xBF, 0x24),
        Phase::Done => (0x34, 0xD3, 0x99),
        Phase::DoneWithErrors => (0xFB, 0xBF, 0x24),
        Phase::Cancelled => (0xF8, 0x71, 0x71),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RowVm {
    pub name: String,
    pub media: MediaKind,
    pub progress: f32,
    /// 0 waiting, 1 active, 2 done, 3 failed, 4 skipped
    pub status: i32,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewModel {
    pub phase: Phase,
    pub state_label: String,
    pub title: String,
    pub path: String,
    pub percent_text: String,
    pub progress: f32,
    pub media: MediaKind,
    pub accent: (Rgb, Rgb),
    pub sizes: String,
    pub speed: String,
    pub eta: String,
    pub rows: Vec<RowVm>,
    pub files_caption: String,
    pub has_more_rows: bool,
    pub graph_line: String,
    pub graph_fill: String,
    pub speed_now: String,
    pub stat_files_left: String,
    pub stat_time_left: String,
    pub stat_status: String,
    pub from: String,
    pub to: String,
    pub started: String,
    pub result: String,
    pub engine: String,
    pub resources: String,
    pub failed_rows: Vec<(String, String)>,
    pub failed_count: i32,
}

fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

fn row_vm(r: &RowSnapshot) -> RowVm {
    let progress = if r.size == 0 {
        if matches!(r.state, ItemState::Done) { 1.0 } else { 0.0 }
    } else {
        (r.copied as f64 / r.size as f64).clamp(0.0, 1.0) as f32
    };
    let (status, label, progress) = match r.state {
        ItemState::Pending => (0, "Waiting".to_string(), 0.0),
        ItemState::Active => (1, format!("{}%", (progress * 100.0) as u32), progress),
        ItemState::Done => (2, "100%".to_string(), 1.0),
        ItemState::Failed => (3, "Failed".to_string(), progress),
        ItemState::Skipped => (4, "Skipped".to_string(), 0.0),
    };
    RowVm { name: r.name.clone(), media: r.media, progress, status, label }
}

fn drive_name(kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::Ssd => "SSD",
        DriveKind::Hdd => "HDD",
        DriveKind::Usb => "USB",
        DriveKind::Network => "Network",
        DriveKind::Unknown => "Disk",
    }
}

fn buffer_label(bytes: usize) -> String {
    const MIB: usize = 1 << 20;
    if bytes >= MIB && bytes % MIB == 0 { format!("{} MB", bytes / MIB) } else { format::bytes(bytes as u64) }
}

fn clock_time(t: Option<SystemTime>) -> Option<String> {
    use chrono::{DateTime, Local};
    t.map(|t| DateTime::<Local>::from(t).format("%H:%M:%S").to_string())
}

fn title(snap: &Snapshot, phase: Phase) -> String {
    let n = snap.total_items;
    let subject = if n == 1 {
        snap.rows.first().map(|r| r.name.clone()).unwrap_or_else(|| "1 item".into())
    } else {
        plural(n, "item", "items")
    };
    match phase {
        Phase::Queued => "Waiting in queue…".into(),
        Phase::Running if n == 0 => "Preparing…".into(),
        Phase::Running => format!("{} {}…", snap.kind.progressive(), subject),
        Phase::Paused => format!("Paused · {} {}", snap.kind.progressive(), subject),
        Phase::Done => format!("{} {}", snap.kind.past(), subject),
        Phase::DoneWithErrors => {
            format!("Finished with {}", plural(snap.failed_items, "error", "errors"))
        }
        Phase::Cancelled => "Transfer cancelled".into(),
    }
}

fn state_label(snap: &Snapshot, phase: Phase) -> &'static str {
    match phase {
        Phase::Queued => "Queued",
        Phase::Running if snap.scanning && snap.total_items == 0 => "Preparing",
        Phase::Running => match snap.kind {
            JobKind::Copy => "Copying",
            JobKind::Move => "Moving",
        },
        Phase::Paused => "Paused",
        Phase::Done => "Done",
        Phase::DoneWithErrors => "Done with errors",
        Phase::Cancelled => "Cancelled",
    }
}

/// Builds everything the window needs. `resources` is a pre-formatted
/// "CPU … · RAM …" string supplied by the app's system monitor.
pub fn build(snap: &Snapshot, resources: &str) -> ViewModel {
    let phase = Phase::of(snap.state);
    let progress = snap.percent() as f32;

    let sizes = if snap.total_bytes == 0 {
        if snap.scanning { "Scanning…".to_string() } else { String::new() }
    } else {
        format!("{} / {}", format::bytes(snap.done_bytes), format::bytes(snap.total_bytes))
    };

    let (speed, eta) = match phase {
        Phase::Queued => ("—".to_string(), "—".to_string()),
        Phase::Running => (
            format::speed(snap.speed),
            format!("{} remaining", format::clock(snap.eta)),
        ),
        Phase::Paused => ("Paused".to_string(), format!("{} remaining", format::clock(snap.eta))),
        Phase::Done | Phase::DoneWithErrors => (
            format!("avg {}", format::speed(snap.avg_speed)),
            format!("took {}", format::clock(Some(snap.elapsed))),
        ),
        Phase::Cancelled => ("—".to_string(), format!("after {}", format::clock(Some(snap.elapsed)))),
    };

    let from = snap.source_dir.as_deref().map(format::folder_label).unwrap_or_default();
    let to = format::folder_label(&snap.dest);
    let path = if from.is_empty() {
        format::shorten_path(&to, 60)
    } else {
        format!("{} → {}", format::shorten_path(&from, 30), format::shorten_path(&to, 30))
    };

    let (graph_line, graph_fill) = format::graph_paths(&snap.history, format::GRAPH_SIZE.0, format::GRAPH_SIZE.1);
    let engine = snap
        .engine
        .map(|e| {
            format!(
                "{} → {} · {} buffer · {}",
                drive_name(e.src),
                drive_name(e.dst),
                buffer_label(e.profile.buffer_size),
                plural(e.profile.workers as u64, "stream", "streams")
            )
        })
        .unwrap_or_else(|| "Detecting drives…".into());

    let started = match (clock_time(snap.started), clock_time(snap.finished)) {
        (Some(s), Some(f)) => format!("{s} → {f}  ·  {}", format::clock(Some(snap.elapsed))),
        (Some(s), None) => format!("{s}  ·  elapsed {}", format::clock(Some(snap.elapsed))),
        _ => "—".to_string(),
    };

    let result = format!(
        "{} done · {} skipped · {} failed",
        snap.done_items, snap.skipped_items, snap.failed_items
    );

    let stat_time_left = match phase {
        Phase::Running | Phase::Paused => format::clock(snap.eta),
        Phase::Queued => "--:--:--".to_string(),
        _ => "00:00:00".to_string(),
    };

    ViewModel {
        phase,
        state_label: state_label(snap, phase).to_string(),
        title: title(snap, phase),
        path,
        percent_text: if phase == Phase::Queued { "—".into() } else { format!("{}%", (progress * 100.0).floor() as u32) },
        progress,
        media: snap.media,
        accent: accent_for(phase, snap.media),
        sizes,
        speed,
        eta,
        rows: snap.rows.iter().map(row_vm).collect(),
        files_caption: if snap.total_items == 0 {
            String::new()
        } else {
            format!("{} left of {}", snap.remaining_items(), snap.total_items)
        },
        has_more_rows: snap.total_items > 3,
        graph_line,
        graph_fill,
        speed_now: format::speed(snap.speed),
        stat_files_left: snap.remaining_items().to_string(),
        stat_time_left,
        stat_status: state_label(snap, phase).to_string(),
        from: format::shorten_path(&from, 56),
        to: format::shorten_path(&to, 56),
        started,
        result,
        engine,
        resources: resources.to_string(),
        failed_rows: snap
            .failed
            .iter()
            .take(4)
            .map(|r| (r.name.clone(), r.error.clone().unwrap_or_default()))
            .collect(),
        failed_count: snap.failed_items as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustopy_core::tuning::Profile;
    use rustopy_core::EngineInfo;
    use std::path::PathBuf;
    use std::time::Duration;

    fn row(name: &str, media: MediaKind, state: ItemState, size: u64, copied: u64) -> RowSnapshot {
        RowSnapshot {
            name: name.into(),
            src: PathBuf::from(name),
            dst: PathBuf::from(name),
            media,
            size,
            copied,
            state,
            error: None,
        }
    }

    fn snapshot(state: JobState) -> Snapshot {
        Snapshot {
            kind: JobKind::Copy,
            dest: PathBuf::from(r"C:\Users\Hamid\Pictures"),
            source_dir: Some(PathBuf::from(r"D:\Wallpapers\Nature")),
            state,
            scanning: false,
            total_items: 247,
            done_items: 150,
            skipped_items: 2,
            failed_items: 0,
            total_bytes: 19_649_000_000,
            done_bytes: 13_300_000_000,
            speed: 914_358_272.0,
            peak_speed: 1.0e9,
            avg_speed: 7.0e8,
            eta: Some(Duration::from_secs(12)),
            media: MediaKind::Image,
            rows: vec![
                row("landscape_001.jpg", MediaKind::Image, ItemState::Done, 100, 100),
                row("ambient-music.mp3", MediaKind::Audio, ItemState::Active, 100, 72),
                row("document.pdf", MediaKind::Document, ItemState::Pending, 100, 0),
            ],
            failed: vec![],
            history: vec![1.0, 2.0, 3.0],
            started: None,
            finished: None,
            elapsed: Duration::from_secs(21),
            engine: Some(EngineInfo {
                src: DriveKind::Ssd,
                dst: DriveKind::Ssd,
                profile: Profile { buffer_size: 8 << 20, workers: 2, pipeline_min: 4 << 20, preallocate: true },
            }),
        }
    }

    #[test]
    fn running_view_matches_the_mockup() {
        let vm = build(&snapshot(JobState::Running), "CPU 3% · RAM 48 MB");
        assert_eq!(vm.title, "Copying 247 items…");
        assert_eq!(vm.percent_text, "67%");
        assert_eq!(vm.sizes, "12.4 GB / 18.3 GB");
        assert_eq!(vm.speed, "872 MB/s");
        assert_eq!(vm.eta, "00:00:12 remaining");
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(vm.path, format!(r"D:\Wallpapers\Nature{sep} → C:\Users\Hamid\Pictures{sep}"));
        assert_eq!(vm.state_label, "Copying");
        assert_eq!(vm.files_caption, "95 left of 247");
        assert!(vm.has_more_rows);
        assert_eq!(vm.engine, "SSD → SSD · 8 MB buffer · 2 streams");
        assert_eq!(vm.resources, "CPU 3% · RAM 48 MB");
        assert_eq!(vm.result, "150 done · 2 skipped · 0 failed");
    }

    #[test]
    fn rows_show_percent_status_and_waiting() {
        let vm = build(&snapshot(JobState::Running), "");
        assert_eq!(vm.rows[0].label, "100%");
        assert_eq!(vm.rows[0].status, 2);
        assert_eq!(vm.rows[1].label, "72%");
        assert_eq!(vm.rows[1].status, 1);
        assert!((vm.rows[1].progress - 0.72).abs() < 1e-6);
        assert_eq!(vm.rows[2].label, "Waiting");
        assert_eq!(vm.rows[2].status, 0);
    }

    #[test]
    fn image_bar_is_yellow_and_audio_is_blue() {
        let (img, _) = media_colors(MediaKind::Image);
        let (aud, _) = media_colors(MediaKind::Audio);
        assert_eq!(img, (0xFB, 0xBF, 0x24));
        assert_eq!(aud, (0x4C, 0x8D, 0xF6));
        assert_eq!(build(&snapshot(JobState::Running), "").accent.0, img);
        let mut s = snapshot(JobState::Running);
        s.media = MediaKind::Audio;
        assert_eq!(build(&s, "").accent.0, aud);
    }

    #[test]
    fn paused_queued_and_cancelled_titles() {
        assert_eq!(build(&snapshot(JobState::Paused), "").title, "Paused · Copying 247 items");
        assert_eq!(build(&snapshot(JobState::Paused), "").speed, "Paused");
        let q = build(&snapshot(JobState::Queued), "");
        assert_eq!(q.title, "Waiting in queue…");
        assert_eq!(q.percent_text, "—");
        assert_eq!(build(&snapshot(JobState::Cancelled), "").title, "Transfer cancelled");
    }

    #[test]
    fn finished_views() {
        let done = build(&snapshot(JobState::Finished), "");
        assert_eq!(done.title, "Copied 247 items");
        assert_eq!(done.eta, "took 00:00:21");
        assert_eq!(done.accent.0, (0x34, 0xD3, 0x99));
        let mut s = snapshot(JobState::FinishedWithErrors);
        s.failed_items = 3;
        s.failed = vec![RowSnapshot { error: Some("Access is denied".into()), ..row("a.bin", MediaKind::Other, ItemState::Failed, 1, 0) }];
        let vm = build(&s, "");
        assert_eq!(vm.title, "Finished with 3 errors");
        assert_eq!(vm.failed_count, 3);
        assert_eq!(vm.failed_rows, vec![("a.bin".to_string(), "Access is denied".to_string())]);
    }

    #[test]
    fn single_file_uses_its_name() {
        let mut s = snapshot(JobState::Running);
        s.total_items = 1;
        s.rows = vec![row("holiday.mp4", MediaKind::Video, ItemState::Active, 10, 5)];
        let vm = build(&s, "");
        assert_eq!(vm.title, "Copying holiday.mp4…");
        assert!(!vm.has_more_rows);
    }

    #[test]
    fn scanning_before_anything_is_known() {
        let mut s = snapshot(JobState::Running);
        s.total_items = 0;
        s.total_bytes = 0;
        s.done_bytes = 0;
        s.scanning = true;
        s.rows.clear();
        let vm = build(&s, "");
        assert_eq!(vm.title, "Preparing…");
        assert_eq!(vm.sizes, "Scanning…");
        assert_eq!(vm.state_label, "Preparing");
    }

    #[test]
    fn move_uses_move_wording() {
        let mut s = snapshot(JobState::Running);
        s.kind = JobKind::Move;
        assert_eq!(build(&s, "").title, "Moving 247 items…");
        s.state = JobState::Finished;
        assert_eq!(build(&s, "").title, "Moved 247 items");
    }
}
