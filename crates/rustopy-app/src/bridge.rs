//! Pushes a [`ViewModel`] into a Slint window.

use crate::ui::{FailedRowData, FileRowData, MediaKind as UiMedia, TransferWindow, UiState};
use crate::view::{chip_color, media_colors, Phase, Rgb, ViewModel};
use rustopy_core::MediaKind;
use slint::{Color, Model, ModelRc, VecModel};
use std::rc::Rc;

pub fn color(c: Rgb) -> Color {
    Color::from_rgb_u8(c.0, c.1, c.2)
}

pub fn ui_media(kind: MediaKind) -> UiMedia {
    match kind {
        MediaKind::Image => UiMedia::Image,
        MediaKind::Audio => UiMedia::Audio,
        MediaKind::Video => UiMedia::Video,
        MediaKind::Document => UiMedia::Document,
        MediaKind::Archive => UiMedia::Archive,
        MediaKind::Code => UiMedia::Code,
        MediaKind::Folder => UiMedia::Folder,
        MediaKind::Other => UiMedia::Other,
    }
}

fn ui_state(phase: Phase) -> UiState {
    match phase {
        Phase::Queued => UiState::Queued,
        Phase::Running => UiState::Running,
        Phase::Paused => UiState::Paused,
        Phase::Done => UiState::Done,
        Phase::DoneWithErrors => UiState::DoneErrors,
        Phase::Cancelled => UiState::Cancelled,
    }
}

/// The two list models of a transfer window, updated in place so the
/// repeaters (and their animations) are not rebuilt on every tick.
pub struct Models {
    pub rows: Rc<VecModel<FileRowData>>,
    pub failed: Rc<VecModel<FailedRowData>>,
}

impl Models {
    pub fn attach(window: &TransferWindow) -> Models {
        let rows = Rc::new(VecModel::default());
        let failed = Rc::new(VecModel::default());
        window.set_rows(ModelRc::from(rows.clone()));
        window.set_failed_rows(ModelRc::from(failed.clone()));
        Models { rows, failed }
    }
}

/// Makes `model` equal to `items`, touching only rows that changed.
pub fn sync<T: Clone + PartialEq + 'static>(model: &VecModel<T>, items: Vec<T>) {
    let common = model.row_count().min(items.len());
    for (i, item) in items.iter().take(common).enumerate() {
        if model.row_data(i).as_ref() != Some(item) {
            model.set_row_data(i, item.clone());
        }
    }
    while model.row_count() > items.len() {
        model.remove(model.row_count() - 1);
    }
    for item in items.into_iter().skip(common) {
        model.push(item);
    }
}

pub fn apply(w: &TransferWindow, m: &Models, vm: &ViewModel) {
    w.set_ui_state(ui_state(vm.phase));
    w.set_state_label(vm.state_label.as_str().into());
    w.set_state_color(color(chip_color(vm.phase)));
    w.set_title_text(vm.title.as_str().into());
    w.set_path_text(vm.path.as_str().into());
    w.set_percent_text(vm.percent_text.as_str().into());
    w.set_progress(vm.progress);
    w.set_accent(color(vm.accent.0));
    w.set_accent_2(color(vm.accent.1));
    w.set_media(ui_media(vm.media));
    w.set_sizes_text(vm.sizes.as_str().into());
    w.set_speed_text(vm.speed.as_str().into());
    w.set_eta_text(vm.eta.as_str().into());
    w.set_files_caption(vm.files_caption.as_str().into());
    w.set_has_more_rows(vm.has_more_rows);

    let rows = vm
        .rows
        .iter()
        .map(|r| {
            let (c1, c2) = media_colors(r.media);
            FileRowData {
                name: r.name.as_str().into(),
                media: ui_media(r.media),
                c1: color(c1),
                c2: color(c2),
                progress: r.progress,
                status: r.status,
                label: r.label.as_str().into(),
            }
        })
        .collect();
    sync(&m.rows, rows);

    // Details are only worth computing while they are visible.
    if w.get_details_open() {
        w.set_graph_line(vm.graph_line.as_str().into());
        w.set_graph_fill(vm.graph_fill.as_str().into());
        w.set_speed_now_text(vm.speed_now.as_str().into());
        w.set_stat_files_left(vm.stat_files_left.as_str().into());
        w.set_stat_time_left(vm.stat_time_left.as_str().into());
        w.set_stat_status(vm.stat_status.as_str().into());
        w.set_from_text(vm.from.as_str().into());
        w.set_to_text(vm.to.as_str().into());
        w.set_started_text(vm.started.as_str().into());
        w.set_result_text(vm.result.as_str().into());
        w.set_engine_text(vm.engine.as_str().into());
        w.set_resources_text(vm.resources.as_str().into());
    }
    let failed = vm
        .failed_rows
        .iter()
        .map(|(name, error)| FailedRowData { name: name.as_str().into(), error: error.as_str().into() })
        .collect();
    sync(&m.failed, failed);
    w.set_failed_count(vm.failed_count);
}
