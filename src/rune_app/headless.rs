use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;

use capture_protocol_core::configuration::{ConfigurationState, DeviceSensorConfiguration};
use capture_protocol_core::wire;
use native_stream_types::recording_context::{
    ContextField, ContextValue, LoadingMode, RecordingContext, RecordingIntent, TextField,
};
use rune::Tx;

use crate::rune_app::{
    preview::{PreviewFrame, PreviewFrameError},
    recording_context::{
        CompletionEvidence, ProvenanceNotice, RecordingProvenance, ValidationEvidence, ValueState,
    },
    settings::SettingsGroup,
    shell::{
        CaptureSource, CommandStateSnapshot, PaintedPreviewFrame, RecordingPhase, RerunPhase,
        SessionPhase, SessionSnapshot, ShellSnapshot,
    },
    state::AppState,
    windows::{self, WindowSlot},
};

const SCENE_FRAME_INTERVAL_FPS: f64 = 30.0;
const SCENE_FRAME_WIDTH: u32 = 64;
const SCENE_FRAME_HEIGHT: u32 = 36;
const SCENE_FRAME_NARROW_WIDTH: u32 = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HeadlessScene {
    Capture,
    Settings,
    CameraControls,
    RecordingContext,
    Provenance,
    About,
    PreviewMotion,
}

impl HeadlessScene {
    pub const ALL: [Self; 7] = [
        Self::Capture,
        Self::Settings,
        Self::CameraControls,
        Self::RecordingContext,
        Self::Provenance,
        Self::About,
        Self::PreviewMotion,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Settings => "settings",
            Self::CameraControls => "camera-controls",
            Self::RecordingContext => "recording-context",
            Self::Provenance => "provenance",
            Self::About => "about",
            Self::PreviewMotion => "preview-motion",
        }
    }

    pub fn apply(self, state: &mut AppState) {
        reset_scene_driver();
        match self {
            Self::Capture => apply_capture_scene(state),
            Self::Settings => apply_settings_scene(state),
            Self::CameraControls => apply_camera_controls_scene(state),
            Self::RecordingContext => apply_recording_context_scene(state),
            Self::Provenance => apply_provenance_scene(state),
            Self::About => apply_about_scene(state),
            Self::PreviewMotion => apply_preview_motion_scene(state),
        }
    }
}

pub static SCENES: &[(&'static str, fn(&mut AppState))] = &[
    ("capture", apply_capture_scene),
    ("settings", apply_settings_scene),
    ("camera-controls", apply_camera_controls_scene),
    ("recording-context", apply_recording_context_scene),
    ("provenance", apply_provenance_scene),
    ("about", apply_about_scene),
    ("preview-motion", apply_preview_motion_scene),
];

#[derive(Clone, Copy, Debug)]
struct PreviewMotionState {
    sequence: u64,
}

thread_local! {
    static PREVIEW_MOTION: Cell<Option<PreviewMotionState>> = const { Cell::new(None) };
}

fn reset_scene_driver() {
    PREVIEW_MOTION.with(|slot| slot.set(None));
}

pub(crate) fn poll_scene_motion(state: &mut AppState, clock: f64, _tx: &mut Tx) -> bool {
    let current = PREVIEW_MOTION.with(Cell::get);
    let Some(motion) = current else {
        return false;
    };
    let elapsed_frames = if clock.is_finite() && clock > 0.0 {
        (clock * SCENE_FRAME_INTERVAL_FPS).floor() as u64
    } else {
        0
    };
    let sequence = 1_u64.saturating_add(elapsed_frames);
    if sequence <= motion.sequence {
        return false;
    }
    PREVIEW_MOTION.with(|slot| slot.set(Some(PreviewMotionState { sequence })));
    let width = if sequence % 2 == 0 {
        SCENE_FRAME_NARROW_WIDTH
    } else {
        SCENE_FRAME_WIDTH
    };
    let playhead = (sequence % 60) as f32 / 60.0;
    install_scene_frame(state, sequence, width, SCENE_FRAME_HEIGHT, playhead);
    true
}

fn build_scene_frame(
    sequence: u64,
    width: u32,
    height: u32,
) -> Result<PreviewFrame, PreviewFrameError> {
    let total_pixels = u64::from(width) * u64::from(height);
    let mut pixels: Vec<u8> = Vec::new();
    for index in 0..total_pixels {
        let value = match (index + sequence) % 7 {
            0 => 1,
            1 => 2,
            _ => 0,
        };
        pixels.push(value);
    }
    PreviewFrame::from_compact(
        sequence,
        sequence.saturating_mul(33_333),
        pixels,
        width,
        height,
        width,
        height,
    )
}

fn install_scene_frame(
    state: &mut AppState,
    sequence: u64,
    width: u32,
    height: u32,
    playhead: f32,
) {
    let Ok(frame) = build_scene_frame(sequence, width, height) else {
        return;
    };
    let frame = Arc::new(frame);
    let sender = state.preview.frame_sender();
    if sender.submit_shared(Arc::clone(&frame)).is_ok() {
        state.preview.record_displayed_frame(frame);
        state.preview.set_playhead(playhead);
        state.shell.mark_painted_preview_frame(PaintedPreviewFrame {
            sequence,
            sensor_width: width,
            sensor_height: height,
        });
    }
}

fn apply_running_synthetic(state: &mut AppState) {
    state.shell.sync_snapshot(ShellSnapshot {
        revision: 1,
        session: SessionSnapshot {
            generation: 1,
            phase: SessionPhase::Running,
            source: Some(CaptureSource::Synthetic),
            camera_ready: false,
            message: "Running".to_owned(),
            retryable: false,
        },
        status_message: Some("Running".to_owned()),
        ..Default::default()
    });
    state.shell.sync_command_state(CommandStateSnapshot {
        revision: 1,
        recording_phase: Some(RecordingPhase::Idle),
        preview_paused: Some(false),
        rerun_phase: RerunPhase::Disabled,
        ..Default::default()
    });
}

fn apply_capture_scene(state: &mut AppState) {
    apply_running_synthetic(state);
    install_scene_frame(state, 1, SCENE_FRAME_WIDTH, SCENE_FRAME_HEIGHT, 0.125);
}

fn apply_settings_scene(state: &mut AppState) {
    state.settings.highlight_group(SettingsGroup::Startup);
    scene_surface(state, WindowSlot::Settings);
}

fn apply_camera_controls_scene(state: &mut AppState) {
    state.device_controls.open = true;
    state.device_controls.expert_raw_thresholds = true;
    scene_surface(state, WindowSlot::CameraControls);
}

fn apply_recording_context_scene(state: &mut AppState) {
    state
        .recording_context
        .open_editor(RecordingContext::default());
    state
        .recording_context
        .set_intent(RecordingIntent::ResearchDeclared);
    state
        .recording_context
        .set_loading(LoadingMode::Pressure);
    let field = ContextField::Text(TextField::SkinSample);
    state
        .recording_context
        .set_field_state(field, ValueState::Supplied);
    state
        .recording_context
        .set_field_text(field, "bench fixture");
    scene_surface(state, WindowSlot::RecordingContext);
}

fn provenance_fixture() -> RecordingProvenance {
    let mut requested = DeviceSensorConfiguration::default();
    requested.biases.diff_on = 77;
    let configuration = ConfigurationState {
        session_generation: 4,
        request_id: 5,
        acknowledged_request_id: 3,
        requested,
        current: None,
        current_origin: wire::ValueOrigin::Unknown,
        applied: None,
        applied_origin: wire::ValueOrigin::Unknown,
        apply_status: wire::ApplyStatus::AppliedUnverified,
        readback_mode: wire::ReadbackMode::ApplicationShadow,
        transport: Default::default(),
        visualization: Default::default(),
        recording: Default::default(),
        error: None,
    };
    RecordingProvenance {
        path: PathBuf::from("/records/bench-scene.mcap"),
        context: Some(RecordingContext {
            intent: RecordingIntent::ResearchDeclared,
            loading_mode: LoadingMode::Pressure,
            skin_sample: ContextValue::Known("recorded sample".to_owned()),
            ..Default::default()
        }),
        configuration: Some(configuration),
        validation: ValidationEvidence {
            completion: Some(CompletionEvidence::LegacyUnknown),
            completion_detail: Some("legacy_unknown".to_owned()),
            event_count: Some(128),
            trigger_count: Some(16),
            source_sha256: Some("c".repeat(64)),
            capabilities: None,
        },
        notices: vec![
            ProvenanceNotice::configuration("Apply status", "Applied, not verified"),
            ProvenanceNotice::legacy("Loading mode", "Pressure"),
            ProvenanceNotice::inspection("Configuration packet unavailable"),
        ],
    }
}

fn apply_provenance_scene(state: &mut AppState) {
    state.recording_context.open_inspector(provenance_fixture());
    scene_surface(state, WindowSlot::RecordingContext);
}

fn apply_about_scene(state: &mut AppState) {
    scene_surface(state, WindowSlot::About);
}

fn apply_preview_motion_scene(state: &mut AppState) {
    apply_running_synthetic(state);
    install_scene_frame(state, 1, SCENE_FRAME_WIDTH, SCENE_FRAME_HEIGHT, 0.0);
    PREVIEW_MOTION.with(|slot| slot.set(Some(PreviewMotionState { sequence: 1 })));
}

fn scene_surface(state: &mut AppState, slot: WindowSlot) {
    if !slot.is_secondary() {
        return;
    }
    if let Some(spec) = windows::shared_window_spec(slot) {
        rune::scene_window(spec);
    }
    state.windows.mark_surface_open(slot);
}

#[cfg(test)]
mod tests;
