use crate::*;
use gpui::Window;

pub(crate) struct CaptureViewModel {
    pub(crate) palette: ui_design::Palette,
    pub(crate) layout: ui_design::ShellLayout,
    pub(crate) snapshot: Snapshot,
    pub(crate) preferences: settings::Settings,
    pub(crate) developer_mode: bool,
    pub(crate) recording_phase: Option<capture_protocol::wire::RecordingPhase>,
    pub(crate) recording_live: bool,
    pub(crate) recording_elapsed_label: String,
    pub(crate) recording_color: u32,
    pub(crate) recording_status_text: String,
    pub(crate) active: bool,
    pub(crate) fit_to_window: bool,
    pub(crate) output_folder_name: String,
}

impl CaptureViewModel {
    pub(crate) fn capture(capture: &CaptureWindow, window: &Window) -> Self {
        let palette = ui_design::Palette::for_appearance(window.appearance());
        let viewport = window.viewport_size();
        let layout = ui_design::shell_layout(viewport.width.into(), viewport.height.into());
        let snapshot = capture.supervisor.snapshot();
        let sensor_clock_us = snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.acquisition.sensor_clock_us);
        let recording_phase = capture.command_state.recording_phase();
        let recording_live = matches!(
            recording_phase,
            Some(
                capture_protocol::wire::RecordingPhase::Starting
                    | capture_protocol::wire::RecordingPhase::Recording
                    | capture_protocol::wire::RecordingPhase::Flushing
            )
        );
        let recording_elapsed_label = capture
            .recording_clock
            .elapsed(std::time::Instant::now(), sensor_clock_us)
            .map(recording_presentation::format_elapsed)
            .unwrap_or_else(|| "00:00".to_owned());
        let recording_color = match recording_phase {
            Some(capture_protocol::wire::RecordingPhase::Starting)
            | Some(capture_protocol::wire::RecordingPhase::Flushing) => palette.warning,
            Some(capture_protocol::wire::RecordingPhase::Recording) => palette.danger,
            _ => palette.secondary,
        };
        let recording_status_text = format!(
            "{} {}",
            recording_presentation::recording_symbol(recording_phase),
            recording_presentation::recording_summary(recording_phase)
        );
        let active = matches!(
            snapshot.phase,
            Phase::Starting | Phase::Running | Phase::Stopping
        );
        let preferences = capture
            .preferences
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let developer_mode = preferences.developer_mode();
        let fit_to_window = preferences.fit_to_window();
        let output_folder_name = preferences
            .output_dir()
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| preferences.output_dir().display().to_string());
        Self {
            palette,
            layout,
            snapshot,
            preferences,
            developer_mode,
            recording_phase,
            recording_live,
            recording_elapsed_label,
            recording_color,
            recording_status_text,
            active,
            fit_to_window,
            output_folder_name,
        }
    }
}
