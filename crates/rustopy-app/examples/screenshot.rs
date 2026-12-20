//! Renders the UI with the software renderer into PPM files, so the design can
//! be reviewed on any machine: `cargo run -p rustopy-app --example screenshot -- <out-dir>`.

use rustopy_app::bridge::{self, Models};
use rustopy_app::ui::{SettingsWindow, Theme, TransferWindow};
use rustopy_app::view;
use rustopy_core::tuning::{DriveKind, Profile};
use rustopy_core::{EngineInfo, ItemState, JobKind, JobState, MediaKind, RowSnapshot, Snapshot};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel, SharedPixelBuffer};
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

struct TestPlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl slint::platform::Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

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

fn sample(state: JobState, many_rows: bool) -> Snapshot {
    let mut rows = vec![
        row("landscape_001.jpg", MediaKind::Image, ItemState::Done, 100, 100),
        row("ambient-music.mp3", MediaKind::Audio, ItemState::Active, 100, 72),
        row("document.pdf", MediaKind::Document, ItemState::Pending, 100, 0),
    ];
    if many_rows {
        rows.extend([
            row("holiday-clip.mp4", MediaKind::Video, ItemState::Pending, 100, 0),
            row("backup-2026.zip", MediaKind::Archive, ItemState::Pending, 100, 0),
            row("main.rs", MediaKind::Code, ItemState::Pending, 100, 0),
            row("notes", MediaKind::Other, ItemState::Pending, 100, 0),
            row("sunset.png", MediaKind::Image, ItemState::Skipped, 100, 0),
        ]);
    }
    let history: Vec<f32> = (0..120)
        .map(|i| 8.0e8 + ((i as f32) * 0.21).sin() * 1.2e8 + ((i as f32) * 0.07).cos() * 9.0e7)
        .collect();
    Snapshot {
        kind: JobKind::Copy,
        dest: PathBuf::from(r"C:\Users\Hamid\Pictures"),
        source_dir: Some(PathBuf::from(r"D:\Wallpapers\Nature")),
        state,
        scanning: false,
        total_items: 247,
        done_items: 150,
        skipped_items: 8,
        failed_items: 0,
        total_bytes: 19_649_000_000,
        done_bytes: 13_300_000_000,
        speed: 914_358_272.0,
        peak_speed: 1.0e9,
        avg_speed: 7.4e8,
        eta: Some(Duration::from_secs(12)),
        media: MediaKind::Image,
        rows,
        failed: vec![],
        history,
        started: Some(std::time::SystemTime::now() - Duration::from_secs(21)),
        finished: None,
        elapsed: Duration::from_secs(21),
        engine: Some(EngineInfo {
            src: DriveKind::Ssd,
            dst: DriveKind::Ssd,
            profile: Profile { buffer_size: 8 << 20, workers: 2, pipeline_min: 4 << 20, preallocate: true },
        }),
    }
}

fn render(window: &Rc<MinimalSoftwareWindow>, height: u32, path: &std::path::Path) {
    let width = 460u32;
    window.set_size(PhysicalSize::new(width, height));
    std::thread::sleep(Duration::from_millis(450)); // let property animations settle
    slint::platform::update_timers_and_animations();
    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(width, height);
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(buffer.make_mut_slice(), width as usize);
    });
    let mut file = std::fs::File::create(path).unwrap();
    write!(file, "P6\n{width} {height}\n255\n").unwrap();
    let bytes: Vec<u8> = buffer.as_slice().iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    file.write_all(&bytes).unwrap();
}

fn transfer(
    window: &Rc<MinimalSoftwareWindow>,
    out: &std::path::Path,
    name: &str,
    dark: bool,
    snap: Snapshot,
    tweak: impl FnOnce(&TransferWindow),
) {
    let ui = TransferWindow::new().unwrap();
    ui.global::<Theme>().set_dark(dark);
    let models = Models::attach(&ui);
    tweak(&ui);
    ui.show().unwrap();
    let vm = view::build(&snap, "CPU 3% · RAM 48.2 MB · System CPU 12%");
    bridge::apply(&ui, &models, &vm);
    slint::platform::update_timers_and_animations();
    // Repeaters are instantiated lazily: render once, then read the settled height.
    render(window, 1000, &out.join("scratch.ppm"));
    let height = ui.get_wanted_height().ceil() as u32;
    render(window, height, &out.join(format!("{name}.ppm")));
    ui.hide().unwrap();
}

fn main() {
    let out = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "/tmp/shots".into()));
    std::fs::create_dir_all(&out).unwrap();
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform { window: window.clone() })).unwrap();

    transfer(&window, &out, "01-compact", true, sample(JobState::Running, false), |_| {});
    transfer(&window, &out, "02-details", true, sample(JobState::Running, true), |w| {
        w.set_details_open(true);
        w.set_list_expanded(true);
    });
    transfer(&window, &out, "03-paused", true, sample(JobState::Paused, false), |_| {});
    transfer(&window, &out, "04-done", true, sample(JobState::Finished, false), |_| {});
    transfer(&window, &out, "05-light", false, sample(JobState::Running, false), |w| w.set_details_open(true));
    transfer(&window, &out, "06-confirm", true, sample(JobState::Running, false), |w| w.set_confirm_open(true));
    transfer(&window, &out, "07-conflict", true, sample(JobState::Running, false), |w| {
        w.set_conflict_open(true);
        w.set_conflict_name("landscape_001.jpg".into());
        w.set_conflict_existing("3.21 MB · Dec 03, 2026 10:21".into());
        w.set_conflict_incoming("3.40 MB · Dec 14, 2026 18:02".into());
        w.set_conflict_compare_text("Same size, but the contents differ.".into());
    });
    let mut queued = sample(JobState::Queued, false);
    queued.eta = None;
    queued.speed = 0.0;
    transfer(&window, &out, "08-queued", true, queued, |_| {});

    // settings
    let ui = SettingsWindow::new().unwrap();
    ui.global::<Theme>().set_dark(true);
    ui.set_auto_close(true);
    ui.set_notifications(true);
    ui.set_skip_duplicates(true);
    ui.set_retries_index(2);
    ui.show().unwrap();
    ui.set_diagnostics_text("Version 0.1.2\nShell extension registered: yes\nLoaded in Explorer: yes\nReplace switch: on\nLast shell log line: [1] Explorer copy/move hooks installed".into());
    render(&window, 700, &out.join("scratch.ppm"));
    let height = ui.get_wanted_height().ceil() as u32;
    render(&window, height, &out.join("09-settings.ppm"));
}
