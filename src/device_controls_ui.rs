#[cfg(test)]
use crate::capture_protocol::configuration;
use crate::capture_protocol::{
    configuration::{AttributeCapabilityDescriptor, DeviceSensorConfiguration, RateLimiter},
    wire,
};
use crate::process_supervisor::{
    CalibratedRecordingAdvance, CalibratedRecordingCancellationReason, CalibratedRecordingStage,
    CalibratedRecordingState, HotPixelBaselineCancellation, HotPixelBaselineCancellationReason,
    HotPixelCalibrationStatus, HotPixelMaskApplication, HotPixelMaskSelection, Phase, Snapshot,
    SnapshotSubscription, Supervisor,
};
use crate::ui_design;
use gpui::{
    ClipboardItem, Context, ElementId, FocusHandle, FontWeight, IntoElement, Render, SharedString,
    Subscription, Window, WindowBounds, WindowOptions, div, prelude::*, px, rems, rgb, size,
};
use native_stream_types::PixelMaskEncoding;
use std::time::Duration;

#[path = "device_profile.rs"]
mod device_profile;
#[path = "hot_pixel_model.rs"]
mod hot_pixel_model;
#[path = "device_controls_model.rs"]
mod model;
#[path = "sensor_presets.rs"]
mod sensor_presets;

use device_profile::{
    DRIVER_VERSION, MAX_RATE_LIMITER_EVENTS, MAX_RATE_LIMITER_PERIOD_US, MIN_RATE_LIMITER_PERIOD_US,
};
use hot_pixel_model::*;
use model::*;
use sensor_presets::PresetDriver;

fn hot_pixel_assessment_color(
    assessment: &HotPixelReportAssessment,
    palette: crate::ui_design::Palette,
) -> u32 {
    match assessment {
        HotPixelReportAssessment::Selectable => palette.success,
        HotPixelReportAssessment::Measuring => palette.accent,
        HotPixelReportAssessment::NoBaseline | HotPixelReportAssessment::NoCandidates => {
            palette.secondary
        }
        HotPixelReportAssessment::Stale { .. } | HotPixelReportAssessment::Cancelled { .. } => {
            palette.warning
        }
        HotPixelReportAssessment::Rejected { .. } | HotPixelReportAssessment::Blocked { .. } => {
            palette.danger
        }
    }
}

fn hot_pixel_calibration_status_color(
    status: HotPixelCalibrationStatus,
    palette: crate::ui_design::Palette,
) -> u32 {
    match status {
        HotPixelCalibrationStatus::Current => palette.success,
        HotPixelCalibrationStatus::AwaitingVerification => palette.warning,
        HotPixelCalibrationStatus::Invalidated(_) => palette.danger,
        HotPixelCalibrationStatus::Unavailable(_) => palette.secondary,
    }
}

fn calibrated_recording_color(
    state: &CalibratedRecordingState,
    palette: crate::ui_design::Palette,
) -> u32 {
    match state.stage() {
        CalibratedRecordingStage::Completed => palette.success,
        CalibratedRecordingStage::Failed => palette.danger,
        CalibratedRecordingStage::Cancelled => palette.warning,
        CalibratedRecordingStage::Idle => palette.secondary,
        CalibratedRecordingStage::Baseline
        | CalibratedRecordingStage::Apply
        | CalibratedRecordingStage::Reopen
        | CalibratedRecordingStage::Verification
        | CalibratedRecordingStage::RecordingStart => palette.accent,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditMode {
    Standard,
    ExpertRawThreshold,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum EditSession {
    #[default]
    Closed,
    Editing {
        target: EditTarget,
        buffer: String,
        pristine: bool,
        mode: EditMode,
    },
}

impl EditSession {
    fn begin(target: EditTarget, buffer: String, mode: EditMode) -> Self {
        Self::Editing {
            target,
            buffer,
            pristine: true,
            mode,
        }
    }

    fn is_open(&self) -> bool {
        matches!(self, Self::Editing { .. })
    }

    fn target(&self) -> Option<EditTarget> {
        match self {
            Self::Closed => None,
            Self::Editing { target, .. } => Some(*target),
        }
    }

    fn is_editing(&self, candidate: EditTarget) -> bool {
        self.target() == Some(candidate)
    }

    fn is_expert_raw_threshold(&self) -> bool {
        matches!(
            self,
            Self::Editing {
                mode: EditMode::ExpertRawThreshold,
                ..
            }
        )
    }

    fn buffer(&self) -> Option<&str> {
        match self {
            Self::Closed => None,
            Self::Editing { buffer, .. } => Some(buffer),
        }
    }

    fn buffer_for(&self, target: EditTarget) -> Option<&str> {
        self.is_editing(target).then(|| self.buffer()).flatten()
    }

    fn buffer_len(&self) -> usize {
        self.buffer().map_or(0, str::len)
    }

    fn prepare_input(&mut self) {
        if let Self::Editing {
            buffer, pristine, ..
        } = self
            && *pristine
        {
            buffer.clear();
            *pristine = false;
        }
    }

    fn append(&mut self, text: &str) {
        if let Self::Editing { buffer, .. } = self {
            buffer.push_str(text);
        }
    }

    fn pop(&mut self) {
        if let Self::Editing { buffer, .. } = self {
            buffer.pop();
        }
    }

    fn close(&mut self) {
        *self = Self::Closed;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresetOperation {
    Save,
    Load,
}

impl PresetOperation {
    fn message(self) -> &'static str {
        match self {
            Self::Save => "Choose a new preset filename. Existing files cannot be replaced.",
            Self::Load => "Choose a .sensor-preset file to validate and load into the draft.",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum PresetState {
    #[default]
    Idle,
    Busy(PresetOperation),
    Notice(String),
}

impl PresetState {
    fn is_busy(&self) -> bool {
        matches!(self, Self::Busy(_))
    }

    fn message(&self) -> &str {
        match self {
            Self::Idle => "No preset file selected.",
            Self::Busy(operation) => operation.message(),
            Self::Notice(message) => message,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HotPixelDeadlinePurpose {
    ManualBaseline,
    CalibratedVerification,
}

#[derive(Default)]
enum HotPixelDeadlineState {
    #[default]
    Idle,
    Armed {
        generation: u64,
        purpose: HotPixelDeadlinePurpose,
    },
}

#[derive(Default)]
struct HotPixelDeadlineAdapter {
    state: HotPixelDeadlineState,
    _task: Option<gpui::Task<()>>,
}

impl HotPixelDeadlineAdapter {
    fn arm(&mut self, generation: u64, purpose: HotPixelDeadlinePurpose, task: gpui::Task<()>) {
        self.state = HotPixelDeadlineState::Armed {
            generation,
            purpose,
        };
        self._task = Some(task);
    }

    fn disarm_purpose(&mut self, purpose: HotPixelDeadlinePurpose) {
        if matches!(
            self.state,
            HotPixelDeadlineState::Armed {
                purpose: armed,
                ..
            } if armed == purpose
        ) {
            self.state = HotPixelDeadlineState::Idle;
            self._task = None;
        }
    }

    fn is_armed_for(&self, generation: u64, purpose: HotPixelDeadlinePurpose) -> bool {
        matches!(
            self.state,
            HotPixelDeadlineState::Armed {
                generation: armed_generation,
                purpose: armed_purpose,
            } if armed_generation == generation && armed_purpose == purpose
        )
    }
}

fn sync_hot_pixel_workflow(
    workflow: &mut HotPixelBaselineWorkflow,
    snapshot: &Snapshot,
    supervisor: &Supervisor,
) -> bool {
    let outcome = workflow.synchronize(snapshot);
    let mut disarm_manual = outcome.observed_cancellation.is_some();
    match outcome.action {
        HotPixelSyncAction::None => {}
        HotPixelSyncAction::CancelSourceNotReady => {
            disarm_manual = true;
            match supervisor
                .cancel_hot_pixel_baseline(HotPixelBaselineCancellationReason::SourceNotReady)
            {
                Some(generation) => {
                    workflow.observed_cancellation_generation = Some(generation);
                    workflow.message = hot_pixel_cancellation_copy(HotPixelBaselineCancellation {
                        generation,
                        reason: HotPixelBaselineCancellationReason::SourceNotReady,
                    });
                }
                None => {
                    workflow.message = "The camera session ended while the hot-pixel baseline was running. No report can be applied. Start preview and run Check Hot Pixels again.".into();
                }
            }
        }
        HotPixelSyncAction::StopForBusyRecording => {
            disarm_manual = true;
            match supervisor.stop_hot_pixel_baseline() {
                Ok(_) => {
                    workflow.message = "Recording is no longer idle, so the hot-pixel baseline was stopped. No sensor setting changed. Run the check again once recording is idle.".into();
                }
                Err(error) => workflow.message = error,
            }
        }
    }
    if !snapshot.hot_pixel.is_running() {
        disarm_manual = true;
    }
    disarm_manual
}

impl DeviceControlsController {
    pub(super) fn apply(
        &mut self,
        supervisor: &Supervisor,
        snapshot: &Snapshot,
    ) -> Result<ConfigurationRequest, String> {
        let action = self.prepare_live_apply(snapshot)?;
        self.submit_prepared(supervisor, action)
    }

    pub(super) fn apply_hot_pixel_mask(
        &mut self,
        supervisor: &Supervisor,
        snapshot: &Snapshot,
        application: HotPixelMaskApplication,
    ) -> Result<ConfigurationRequest, String> {
        let action = self.prepare_hot_pixel_mask_apply(snapshot, application)?;
        self.submit_prepared(supervisor, action)
    }

    fn submit_prepared(
        &mut self,
        supervisor: &Supervisor,
        action: PreparedConfigurationAction,
    ) -> Result<ConfigurationRequest, String> {
        match action {
            PreparedConfigurationAction::Sensor(request) => {
                supervisor.submit_configuration_state(request.state)?;
                let submitted = request.expected;
                self.begin_request(submitted, request.requested);
                Ok(submitted)
            }
            PreparedConfigurationAction::HotPixelMask {
                request,
                application,
            } => {
                let request_id =
                    supervisor.submit_hot_pixel_mask_application(request.state, application)?;
                let submitted =
                    ConfigurationRequest::new(request.expected.session_generation, request_id);
                self.begin_request(submitted, request.requested);
                Ok(submitted)
            }
            PreparedConfigurationAction::Reopen(request) => {
                supervisor.submit_camera_reopen_state(request.state)?;
                let submitted = request.expected;
                self.begin_request(submitted, request.requested);
                Ok(submitted)
            }
        }
    }

    pub(super) fn apply_reopen(
        &mut self,
        supervisor: &Supervisor,
        snapshot: &Snapshot,
    ) -> Result<(), String> {
        let action = self.prepare_reopen(snapshot)?;
        let PreparedConfigurationAction::Reopen(request) = action else {
            return Err("Camera reopen requires a reopen request.".into());
        };
        supervisor.submit_camera_reopen_state(request.state)?;
        self.begin_request(request.expected, request.requested);
        Ok(())
    }
}

impl DisplayControlsController {
    pub(super) fn apply(
        &mut self,
        supervisor: &Supervisor,
        snapshot: &Snapshot,
    ) -> Result<(), String> {
        let prepared = self.prepare_apply(snapshot)?;
        supervisor.submit_configuration_state(prepared.state)?;
        self.begin_request(prepared.expected, prepared.requested);
        Ok(())
    }
}

impl HotPixelBaselineWorkflow {
    fn start(
        &mut self,
        supervisor: &Supervisor,
        deadline: &mut HotPixelDeadlineAdapter,
        cx: &mut Context<'_, DeviceControlsWindow>,
    ) {
        let profile = match hot_pixel_capability_profile(&supervisor.snapshot())
            .or_else(|reason| self.profile.ok_or(reason))
        {
            Ok(profile) => profile,
            Err(error) => {
                self.message = error;
                cx.notify();
                return;
            }
        };
        let window = profile.detection.baseline_window;
        match supervisor.start_hot_pixel_baseline() {
            Ok(generation) => {
                self.profile = Some(profile);
                self.selection.clear();
                self.review.reset();
                self.message = format!(
                    "Baseline generation {generation} started. Measuring for up to {} with preview live. No recording file is created. Cover the aperture for a dark defect run and keep biases fixed.",
                    ui_design::format_duration(Some(ui_design::DurationInput::Time(window)))
                );
                self.arm_deadline(generation, window, deadline, cx);
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn stop(
        &mut self,
        supervisor: &Supervisor,
        deadline: &mut HotPixelDeadlineAdapter,
        cx: &mut Context<'_, DeviceControlsWindow>,
    ) {
        match supervisor.stop_hot_pixel_baseline() {
            Ok(generation) => {
                self.message = format!(
                    "Stop requested for baseline generation {generation}. Waiting for the final report. Preview and recording stay independent."
                );
                deadline.disarm_purpose(HotPixelDeadlinePurpose::ManualBaseline);
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn arm_deadline(
        &mut self,
        generation: u64,
        window: Duration,
        deadline: &mut HotPixelDeadlineAdapter,
        cx: &mut Context<'_, DeviceControlsWindow>,
    ) {
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(window).await;
            let _ = this.update(cx, |view, cx| view.finish_hot_pixel_window(generation, cx));
        });
        deadline.arm(generation, HotPixelDeadlinePurpose::ManualBaseline, task);
    }

    fn finish_hot_pixel_window(
        &mut self,
        generation: u64,
        supervisor: &Supervisor,
        deadline: &mut HotPixelDeadlineAdapter,
        cx: &mut Context<'_, DeviceControlsWindow>,
    ) {
        if !deadline.is_armed_for(generation, HotPixelDeadlinePurpose::ManualBaseline) {
            return;
        }
        deadline.disarm_purpose(HotPixelDeadlinePurpose::ManualBaseline);
        if supervisor.snapshot().hot_pixel.awaiting_generation() != Some(generation) {
            cx.notify();
            return;
        }
        match supervisor.stop_hot_pixel_baseline() {
            Ok(_) => {
                let window_copy = self.profile.map_or_else(
                    || "The bounded baseline window closed".to_owned(),
                    |profile| {
                        format!(
                            "The bounded {} baseline window closed",
                            ui_design::format_duration(Some(ui_design::DurationInput::Time(
                                profile.detection.baseline_window
                            )))
                        )
                    },
                );
                self.message = format!(
                    "{window_copy}. Finalizing the report. Preview and recording stay independent."
                );
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn apply_mask(
        &mut self,
        controller: &mut DeviceControlsController,
        supervisor: &Supervisor,
        snapshot: &Snapshot,
    ) -> Result<String, String> {
        let prepared = self.prepare_mask_application(controller, snapshot)?;
        controller.session.set_draft(prepared.draft);
        match controller.apply_hot_pixel_mask(supervisor, snapshot, prepared.application) {
            Ok(request) => {
                self.review.reset();
                Ok(format!(
                    "Submitted request {} with {} selected hot-pixel slot(s) through the camera configuration request. The session calibration is awaiting a post-mask verification report. A driver-call return is not hardware verification.",
                    request.request_id, prepared.selected_count
                ))
            }
            Err(error) => {
                controller.session.set_draft(prepared.original);
                Err(error)
            }
        }
    }
}

pub struct DeviceControlsWindow {
    supervisor: Supervisor,
    controller: DeviceControlsController,
    display_controller: DisplayControlsController,
    snapshot: Snapshot,
    calibrated_recording: CalibratedRecordingState,
    focus_handle: FocusHandle,
    edit_session: EditSession,
    message: String,
    show_expert_raw_thresholds: bool,
    show_advanced_biases: bool,
    show_sensor_rationale: bool,
    show_diagnostics_details: bool,
    preset_state: PresetState,
    hot_pixel: HotPixelBaselineWorkflow,
    hot_pixel_deadline: HotPixelDeadlineAdapter,
    _snapshot_subscription: SnapshotSubscription,
    _snapshot_task: gpui::Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl DeviceControlsWindow {
    pub fn new(supervisor: Supervisor, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        window.set_rem_size(crate::ui_design::rem_size_for_width(f32::from(
            window.viewport_size().width,
        )));
        let appearance = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
        let bounds = cx.observe_window_bounds(window, |_, window, cx| {
            window.set_rem_size(crate::ui_design::rem_size_for_width(f32::from(
                window.viewport_size().width,
            )));
            cx.notify();
        });
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let snapshot_subscription = supervisor.subscribe();
        let snapshot = supervisor.snapshot();
        let mut controller = DeviceControlsController::default();
        controller.sync(&snapshot);
        let mut display_controller = DisplayControlsController::default();
        display_controller.sync(&snapshot);
        let mut hot_pixel = HotPixelBaselineWorkflow::default();
        sync_hot_pixel_workflow(&mut hot_pixel, &snapshot, &supervisor);
        let calibrated_recording = supervisor.calibrated_recording();
        let snapshot_task = crate::spawn_snapshot_updates(
            cx,
            supervisor.clone(),
            snapshot_subscription.clone(),
            |this, snapshot, cx| {
                this.controller.sync(snapshot);
                this.display_controller.sync(snapshot);
                let disarm =
                    sync_hot_pixel_workflow(&mut this.hot_pixel, snapshot, &this.supervisor);
                if disarm {
                    this.hot_pixel_deadline
                        .disarm_purpose(HotPixelDeadlinePurpose::ManualBaseline);
                }
                this.snapshot = snapshot.clone();
                this.advance_calibrated_recording(cx);
                cx.notify();
            },
        );
        Self {
            supervisor,
            controller,
            display_controller,
            snapshot,
            calibrated_recording,
            focus_handle,
            edit_session: EditSession::Closed,
            message: "No draft changes. Camera values stay unavailable until a supported camera connects.".into(),
            show_expert_raw_thresholds: false,
            show_advanced_biases: false,
            show_sensor_rationale: false,
            show_diagnostics_details: false,
            preset_state: PresetState::Idle,
            hot_pixel,
            hot_pixel_deadline: HotPixelDeadlineAdapter::default(),
            _snapshot_subscription: snapshot_subscription,
            _snapshot_task: snapshot_task,
            _subscriptions: vec![appearance, bounds],
        }
    }

    fn begin_edit(&mut self, target: EditTarget, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(configuration) = self.controller.configuration() else {
            return;
        };
        let mode =
            match target {
                EditTarget::Bias(id)
                    if self.show_expert_raw_thresholds
                        && self.snapshot.device_capabilities.as_ref().is_some_and(
                            |capabilities| {
                                raw_threshold_descriptor(capabilities, id).is_some()
                                    && bias_bounds(capabilities, id).is_none()
                            },
                        ) =>
                {
                    EditMode::ExpertRawThreshold
                }
                _ => EditMode::Standard,
            };
        let buffer = match target {
            EditTarget::Bias(id) => bias_value(configuration, id)
                .map(|value| value.to_string())
                .unwrap_or_default(),
            EditTarget::XMask => configuration
                .x_mask
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            EditTarget::YMask => configuration
                .y_mask
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            EditTarget::PixelMask => configuration
                .pixel_mask
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            EditTarget::RatePeriod => configuration
                .rate_limiter
                .as_ref()
                .map(|value| value.reference_period_us.to_string())
                .unwrap_or_default(),
            EditTarget::RateMaximum => configuration
                .rate_limiter
                .as_ref()
                .map(|value| value.maximum_events_per_period.to_string())
                .unwrap_or_default(),
        };
        self.edit_session = EditSession::begin(target, buffer, mode);
        self.focus_handle.focus(window, cx);
        self.message = "Type a value. Press Return to validate and keep it in the draft. Paste is available beside the active editor.".into();
        cx.notify();
    }

    fn preset_input(&self) -> Result<(PresetDraftCheckpoint, PresetDriver), String> {
        if self.preset_state.is_busy() || self.edit_session.is_open() {
            return Err(
                "Finish the active editor or file operation before saving or loading a preset."
                    .into(),
            );
        }
        let snapshot = self.supervisor.snapshot();
        let checkpoint = self.controller.preset_checkpoint(&snapshot)?;
        let driver = snapshot
            .device_capabilities
            .as_ref()
            .ok_or_else(|| "Camera descriptors are unavailable.".to_string())
            .and_then(|capabilities| {
                PresetDriver::from_capabilities(capabilities).map_err(String::from)
            })?;
        Ok((checkpoint, driver))
    }

    fn preset_availability(&self) -> Result<(), String> {
        if self.preset_state.is_busy() || self.edit_session.is_open() {
            return Err(
                "Finish the active editor or file operation before saving or loading a preset."
                    .into(),
            );
        }
        self.controller
            .preset_checkpoint_available(&self.snapshot)?;
        let capabilities = self
            .snapshot
            .device_capabilities
            .as_ref()
            .ok_or_else(|| "Camera descriptors are unavailable.".to_string())?;
        PresetDriver::from_capabilities(capabilities).map(|_| ())?;
        Ok(())
    }

    fn save_preset(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (checkpoint, driver) = match self.preset_input() {
            Ok(input) => input,
            Err(error) => {
                self.preset_state = PresetState::Notice(error);
                cx.notify();
                return;
            }
        };
        self.preset_state = PresetState::Busy(PresetOperation::Save);
        let focus = window.focused(cx);
        let directory = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("/"));
        let selection = cx.prompt_for_new_path(&directory, Some("Camera draft.sensor-preset"));
        cx.spawn_in(window, async move |this, cx| {
            let result = match selection.await {
                Ok(Ok(Some(path))) => cx
                    .background_executor()
                    .spawn(async move {
                        sensor_presets::save_new(&path, driver, checkpoint.draft)
                            .map_err(String::from)
                            .map(|preset| {
                                format!(
                                    "Saved '{}' as an unverified operator draft at {}. {}. Existing files were not replaced.",
                                    preset.name(),
                                    path.display(),
                                    preset.driver().label()
                                )
                            })
                    })
                    .await,
                Ok(Ok(None)) => Ok("Preset save cancelled.".into()),
                Ok(Err(error)) => Err(format!("Cannot open preset save panel: {error}")),
                Err(error) => Err(format!("Preset save panel closed: {error}")),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.preset_state = PresetState::Notice(result.unwrap_or_else(|error| error));
                if let Some(focus) = focus {
                    focus.focus(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn load_preset(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (checkpoint, driver) = match self.preset_input() {
            Ok(input) => input,
            Err(error) => {
                self.preset_state = PresetState::Notice(error);
                cx.notify();
                return;
            }
        };
        self.preset_state = PresetState::Busy(PresetOperation::Load);
        let focus = window.focused(cx);
        let selection = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Load sensor preset into draft".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = match selection.await {
                Ok(Ok(Some(paths))) => match paths.as_slice() {
                    [path] => {
                        let path = path.clone();
                        cx.background_executor()
                            .spawn(async move {
                                sensor_presets::load(&path, &driver)
                                    .map(|preset| Some((path, preset)))
                                    .map_err(String::from)
                            })
                            .await
                    }
                    _ => Err("Select exactly one preset file.".into()),
                },
                Ok(Ok(None)) => Ok(None),
                Ok(Err(error)) => Err(format!("Cannot open preset file panel: {error}")),
                Err(error) => Err(format!("Preset file panel closed: {error}")),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.preset_state = PresetState::Notice(match result {
                    Ok(Some((path, preset))) if !this.edit_session.is_open() => {
                        let snapshot = this.supervisor.snapshot();
                        this.controller.sync(&snapshot);
                        match this.controller.stage_preset(
                            &preset,
                            &checkpoint,
                            &snapshot,
                            this.show_expert_raw_thresholds,
                        ) {
                            Ok(()) => format!(
                                "Loaded '{}' from {} into session {} draft. {}. Review the values, then use Apply for live changes and Reconnect Camera for open-time settings. Hardware state is unverified.",
                                preset.name(),
                                path.display(),
                                checkpoint.session_generation,
                                preset.driver().label()
                            ),
                            Err(error) => error,
                        }
                    }
                    Ok(Some(_)) => "An editor was opened while loading. Finish the edit, then load the preset again.".into(),
                    Ok(None) => "Preset load cancelled.".into(),
                    Err(error) => error,
                });
                if let Some(focus) = focus {
                    focus.focus(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn paste_edit(&mut self, cx: &mut Context<'_, Self>) {
        if !self.edit_session.is_open() {
            return;
        }
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let text = text.replace(['\n', '\r'], " ");
            self.edit_session.prepare_input();
            if self.edit_session.buffer_len().saturating_add(text.len()) <= 512 {
                self.edit_session.append(&text);
                self.message =
                    "Pasted into the active draft editor. Press Return to validate.".into();
            } else {
                self.message = "Editor limit is 512 bytes.".into();
            }
            cx.notify();
        }
    }

    fn on_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if key == "tab" {
            if event.keystroke.modifiers.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            return;
        }
        if !self.focus_handle.contains_focused(window, cx) || !self.edit_session.is_open() {
            return;
        }
        match key {
            "enter" => self.commit_edit(cx),
            "backspace" => {
                self.edit_session.prepare_input();
                if self.edit_session.buffer_len() > 0 {
                    self.edit_session.pop();
                }
                cx.notify();
            }
            "escape" => {
                self.edit_session.close();
                self.message = "Draft editor cancelled.".into();
                cx.notify();
            }
            _ if key.len() == 1
                && key.chars().all(|character| {
                    character.is_ascii_digit() || matches!(character, '-' | ',' | ' ')
                }) =>
            {
                self.edit_session.prepare_input();
                if self.edit_session.buffer_len() < 512 {
                    self.edit_session.append(key);
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    fn commit_edit(&mut self, cx: &mut Context<'_, Self>) {
        let Some(target) = self.edit_session.target() else {
            return;
        };
        let expert_raw_threshold = self.edit_session.is_expert_raw_threshold();
        let buffer = self.edit_session.buffer().unwrap_or_default().to_owned();
        let snapshot = self.supervisor.snapshot();
        if !writes_allowed(&snapshot) {
            self.message =
                "Sensor writes are locked by the active source or live recording state.".into();
            cx.notify();
            return;
        }
        let result = match target {
            EditTarget::Bias(id) if expert_raw_threshold => parse_raw_threshold_code(&buffer)
                .and_then(|value| {
                    self.controller
                        .set_expert_raw_threshold(&snapshot, id, value)
                }),
            EditTarget::Bias(id) => buffer
                .trim()
                .parse::<i16>()
                .map_err(|_| "Enter an integer bias value.".to_string())
                .and_then(|value| {
                    snapshot
                        .device_capabilities
                        .as_ref()
                        .ok_or_else(|| "Device descriptors are unavailable.".to_string())
                        .and_then(|caps| self.controller.set_bias(id, value, caps))
                }),
            EditTarget::XMask | EditTarget::YMask | EditTarget::PixelMask => {
                self.controller.set_mask(target, &buffer)
            }
            EditTarget::RatePeriod => buffer
                .trim()
                .parse::<u16>()
                .map_err(|_| "Enter a 1–200 microsecond reference period.".to_string())
                .and_then(|period| {
                    if !(MIN_RATE_LIMITER_PERIOD_US..=MAX_RATE_LIMITER_PERIOD_US).contains(&period)
                    {
                        return Err("Reference period must be 1–200 microseconds.".into());
                    }
                    let maximum = self
                        .controller
                        .configuration()
                        .and_then(|configuration| configuration.rate_limiter.as_ref())
                        .map(|value| value.maximum_events_per_period)
                        .unwrap_or(1);
                    self.controller.update(|configuration| {
                        configuration.rate_limiter = Some(RateLimiter {
                            reference_period_us: period,
                            maximum_events_per_period: maximum,
                        })
                    })
                }),
            EditTarget::RateMaximum => buffer
                .trim()
                .parse::<u32>()
                .map_err(|_| "Enter an ERC event limit from 0 to 4,194,303.".to_string())
                .and_then(|maximum| {
                    if maximum > MAX_RATE_LIMITER_EVENTS {
                        return Err(
                            "ERC event limit must fit the native 22-bit register (0–4,194,303)."
                                .into(),
                        );
                    }
                    let period = self
                        .controller
                        .configuration()
                        .and_then(|configuration| configuration.rate_limiter.as_ref())
                        .map(|value| value.reference_period_us)
                        .unwrap_or(1);
                    self.controller.update(|configuration| {
                        configuration.rate_limiter = Some(RateLimiter {
                            reference_period_us: period,
                            maximum_events_per_period: maximum,
                        })
                    })
                }),
        };
        match result {
            Ok(()) => {
                self.message = "Draft updated. Apply submits the full configuration. A driver-call return does not prove application or readback.".into();
                self.edit_session.close();
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn change(
        &mut self,
        cx: &mut Context<'_, Self>,
        update: impl FnOnce(&mut DeviceSensorConfiguration),
    ) {
        if let Err(error) = self
            .controller
            .update_when_writable(&self.supervisor.snapshot(), update)
        {
            self.message = error;
        } else {
            self.message = "Draft updated. Not applied to the camera.".into();
        }
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        match self.controller.apply(&self.supervisor, &snapshot) {
            Ok(request) => {
                self.message = format!(
                    "Live sensor changes submitted as request {}. Waiting for the matching driver-call return. Open-time settings remain staged. Application and device readback are not verified.",
                    request.request_id
                )
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn apply_display(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        match self.display_controller.apply(&self.supervisor, &snapshot) {
            Ok(()) => {
                self.message = "Display settings submitted. Waiting for the matching driver-call return. Application and device readback remain unverified.".into()
            }
            Err(error) => self.display_controller.set_error(error),
        }
        cx.notify();
    }

    fn stage_suggested_defaults(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        match self.controller.stage_driver_defaults(&snapshot) {
            Ok(()) => {
                self.message =
                    "Suggested defaults are in the draft. Apply is still required.".into()
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn apply_reopen(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        match self.controller.apply_reopen(&self.supervisor, &snapshot) {
            Ok(()) => {
                self.message = "Reconnecting the same camera with the requested settings. Waiting for a fresh session. Sensor readback remains unavailable.".into()
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn revert(&mut self, cx: &mut Context<'_, Self>) {
        match self.controller.revert() {
            Ok(()) => self.message =
                "Draft restored from the last confirmed settings. Device values stay unverified."
                    .into(),
            Err(error) => self.message = error,
        }
        self.edit_session.close();
        cx.notify();
    }

    fn start_hot_pixel_baseline(&mut self, cx: &mut Context<'_, Self>) {
        self.hot_pixel
            .start(&self.supervisor, &mut self.hot_pixel_deadline, cx);
        self.message = self.hot_pixel.message.clone();
    }

    fn stop_hot_pixel_baseline(&mut self, cx: &mut Context<'_, Self>) {
        self.hot_pixel
            .stop(&self.supervisor, &mut self.hot_pixel_deadline, cx);
        self.message = self.hot_pixel.message.clone();
    }

    fn finish_hot_pixel_window(&mut self, generation: u64, cx: &mut Context<'_, Self>) {
        self.hot_pixel.finish_hot_pixel_window(
            generation,
            &self.supervisor,
            &mut self.hot_pixel_deadline,
            cx,
        );
        self.message = self.hot_pixel.message.clone();
    }

    fn apply_hot_pixel_mask(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        match self
            .hot_pixel
            .apply_mask(&mut self.controller, &self.supervisor, &snapshot)
        {
            Ok(message) => self.message = message,
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn start_calibrated_recording(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        let selection = if self.hot_pixel.selection.is_empty() {
            HotPixelMaskSelection::Detected
        } else {
            HotPixelMaskSelection::Selected(self.hot_pixel.selection.clone())
        };
        let settings =
            crate::settings::Settings::load_outcome_from(&crate::settings::Settings::file_path())
                .ok()
                .flatten()
                .unwrap_or_default();
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let destination = crate::recording_policy::session_stem(settings.output_dir(), timestamp)
            .with_extension("mcap")
            .to_string_lossy()
            .into_owned();
        let accumulation_ms = snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.preview.accumulation_ms)
            .unwrap_or(settings.accumulation_ms());
        match self.supervisor.start_calibrated_recording(
            destination,
            accumulation_ms,
            selection,
            true,
            true,
        ) {
            Ok(()) => {
                let state = self.supervisor.calibrated_recording();
                self.hot_pixel.observe_calibrated_recording(&state);
                self.calibrated_recording = state.clone();
                self.arm_calibrated_deadline(&state, cx);
                self.message = self.hot_pixel.calibrated_message.clone();
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn advance_calibrated_recording(&mut self, cx: &mut Context<'_, Self>) {
        let before = self.supervisor.calibrated_recording();
        if before.is_active() {
            let advance = self.supervisor.advance_calibrated_recording();
            let after = self.supervisor.calibrated_recording();
            self.hot_pixel.observe_calibrated_recording(&after);
            self.calibrated_recording = after.clone();
            self.arm_calibrated_deadline(&after, cx);
            if before.stage() != after.stage() {
                cx.notify();
            }
            if let CalibratedRecordingAdvance::Failed(failure) = advance {
                self.message = failure.copy();
            }
        } else {
            self.hot_pixel.observe_calibrated_recording(&before);
            self.calibrated_recording = before.clone();
            self.arm_calibrated_deadline(&before, cx);
        }
    }

    fn arm_calibrated_deadline(
        &mut self,
        state: &CalibratedRecordingState,
        cx: &mut Context<'_, Self>,
    ) {
        let Some((generation, remaining)) = state.baseline_deadline() else {
            self.hot_pixel_deadline
                .disarm_purpose(HotPixelDeadlinePurpose::CalibratedVerification);
            return;
        };
        if self
            .hot_pixel_deadline
            .is_armed_for(generation, HotPixelDeadlinePurpose::CalibratedVerification)
        {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(remaining.max(Duration::from_millis(10)))
                .await;
            let _ = this.update(cx, |view, cx| view.advance_calibrated_recording(cx));
        });
        self.hot_pixel_deadline.arm(
            generation,
            HotPixelDeadlinePurpose::CalibratedVerification,
            task,
        );
    }

    fn cancel_calibrated_recording(&mut self, cx: &mut Context<'_, Self>) {
        match self
            .supervisor
            .cancel_calibrated_recording(CalibratedRecordingCancellationReason::OperatorRequested)
        {
            Some(cancellation) => {
                let state = self.supervisor.calibrated_recording();
                self.hot_pixel.observe_calibrated_recording(&state);
                self.calibrated_recording = state;
                self.hot_pixel_deadline
                    .disarm_purpose(HotPixelDeadlinePurpose::CalibratedVerification);
                self.message = cancellation.copy();
            }
            None => self.message = "Calibrate and Record is not running.".into(),
        }
        cx.notify();
    }

    fn copy_hot_pixel_summary(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        match snapshot.hot_pixel.latest_report.as_ref() {
            Some(report) => {
                let text = hot_pixel_summary_text(
                    report,
                    snapshot.hot_pixel.requested_generation(),
                    &self.hot_pixel.selection,
                );
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.message =
                    "Copied the hot-pixel detection summary and selected slots to the clipboard."
                        .into();
            }
            None => {
                self.message = "Run Check Hot Pixels before copying a detection summary.".into()
            }
        }
        cx.notify();
    }

    fn copy_mask(&mut self, target: EditTarget, cx: &mut Context<'_, Self>) {
        let text = if let Some(buffer) = self.edit_session.buffer_for(target) {
            buffer.to_owned()
        } else {
            self.controller
                .configuration()
                .and_then(|configuration| mask_words(configuration, target))
                .map(|words| join_mask_words(words))
                .unwrap_or_default()
        };
        if text.is_empty() {
            self.message = "No mask words are available to copy.".into();
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.message = format!("Copied {} words to the clipboard.", mask_label(target));
        }
        cx.notify();
    }

    fn copy_diagnostics(&mut self, cx: &mut Context<'_, Self>) {
        match diagnostics_text(&self.supervisor.snapshot()) {
            Some(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.message = "Copied descriptor and transport details to the clipboard.".into();
            }
            None => {
                self.message =
                    "Diagnostics are unavailable until a camera descriptor set connects.".into()
            }
        }
        cx.notify();
    }
}

impl Drop for DeviceControlsWindow {
    fn drop(&mut self) {
        if self
            .supervisor
            .snapshot()
            .hot_pixel
            .awaiting_generation()
            .is_some()
        {
            let _ = self.supervisor.stop_hot_pixel_baseline();
        }
    }
}

fn diagnostics_text(snapshot: &Snapshot) -> Option<String> {
    let capabilities = snapshot.device_capabilities.as_ref()?;
    let mut lines = vec![
        format!(
            "driver={} version={} model={:?}",
            capabilities.driver_name, capabilities.driver_version, capabilities.model
        ),
        format!(
            "sensor={}x{} schema={} readback={:?}",
            capabilities.width,
            capabilities.height,
            capabilities.configuration_schema_version,
            capabilities.readback_mode
        ),
    ];
    if let Some(diagnostics) = snapshot.diagnostics.as_ref() {
        lines.push(format!("recording_phase={:?}", diagnostics.recording.phase));
    }
    for id in [
        wire::AttributeId::DeviceSerial,
        wire::AttributeId::DeviceName,
        wire::AttributeId::Connection,
        wire::AttributeId::TemperatureCelsius,
        wire::AttributeId::Illuminance,
    ] {
        if let Some(attribute) = capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == id)
        {
            lines.push(format!(
                "attribute path={} readable={} live_value=unavailable",
                attribute.field_path, attribute.readable
            ));
        }
    }
    let active_transport = snapshot
        .configuration_state
        .as_ref()
        .map(|state| &state.transport);
    for id in TRANSPORT_FIELDS {
        if let Some(attribute) = capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == id)
        {
            let active = active_transport
                .and_then(|values| transport_value(values, id))
                .unwrap_or_else(|| "Unavailable".into());
            lines.push(format!(
                "transport id={} path={} host_shadow={} unit={:?} change_mode={:?} default={}",
                attribute.id.raw_value(),
                attribute.field_path,
                active,
                attribute.unit,
                attribute.change_mode,
                format_descriptor_default(attribute)
            ));
        }
    }
    Some(lines.join("\n"))
}

fn caption_with_color(text: impl Into<SharedString>, color: u32) -> gpui::Div {
    let text = text.into();
    div()
        .min_w_0()
        .max_w(gpui::rems(41.))
        .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
        .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
        .text_color(rgb(color))
        .child(text)
}

fn caption_text(text: impl Into<SharedString>, palette: crate::ui_design::Palette) -> gpui::Div {
    caption_with_color(text, palette.secondary)
}

fn section_label(text: &'static str, palette: crate::ui_design::Palette) -> gpui::Div {
    div()
        .min_w_0()
        .pt_1()
        .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
        .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(palette.text))
        .child(text)
}

fn responsive_row(
    label: &'static str,
    selector: &'static str,
    value: impl IntoElement,
    palette: crate::ui_design::Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(ElementId::Name(format!("{selector}-row").into()))
        .debug_selector(move || format!("{selector}-row"))
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_3()
        .gap_y_1()
        .py_1()
        .child(
            div()
                .min_w_0()
                .flex_basis(gpui::rems(10.))
                .flex_shrink(1.)
                .child(label),
        )
        .child(
            div()
                .min_w_0()
                .flex_grow(1.)
                .flex_shrink(1.)
                .flex_basis(gpui::rems(12.))
                .text_color(rgb(palette.text))
                .child(value),
        )
}

fn readable_value_box(
    id: String,
    text: String,
    palette: crate::ui_design::Palette,
    accented: bool,
) -> gpui::Stateful<gpui::Div> {
    let debug_id = id.clone();
    let aria_value = text.clone();
    div()
        .id(ElementId::Name(id.into()))
        .debug_selector(move || format!("{debug_id}-value"))
        .role(gpui::Role::Label)
        .aria_label(aria_value.clone())
        .aria_value(aria_value)
        .w_full()
        .min_w_0()
        .px_2()
        .py_1()
        .border(rems(0.0625))
        .border_color(rgb(if accented {
            palette.accent
        } else {
            palette.border
        }))
        .rounded_md()
        .bg(rgb(palette.inset))
        .overflow_x_scroll()
        .child(
            div()
                .whitespace_nowrap()
                .font_family(ui_design::METRIC_FONT_FAMILY)
                .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .child(text),
        )
}

fn disclosure(
    id: &'static str,
    label: String,
    expanded: bool,
    palette: crate::ui_design::Palette,
    toggle: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    bind_control_activation(
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .tab_index(0)
            .tab_stop(true)
            .role(gpui::Role::Button)
            .aria_label(label.clone())
            .aria_expanded(expanded)
            .aria_keyshortcuts("Enter Space")
            .focus_visible(|style| style.border_color(rgb(palette.accent)))
            .min_h(rems(ui_design::CONTROL_MIN_HEIGHT_REM))
            .w_full()
            .min_w_0()
            .px(rems(0.75))
            .py(rems(0.375))
            .border(rems(0.0625))
            .border_color(rgb(palette.control_border))
            .rounded_md()
            .bg(rgb(palette.inset))
            .text_color(rgb(palette.text))
            .cursor_pointer()
            .child(format!("{} {label}", if expanded { "▾" } else { "▸" })),
        true,
        toggle,
    )
}

impl DeviceControlsWindow {
    fn hot_pixel_card(
        &self,
        snapshot: &Snapshot,
        palette: crate::ui_design::Palette,
        cx: &mut Context<'_, Self>,
    ) -> gpui::Div {
        let report = snapshot.hot_pixel.latest_report.as_ref();
        let profile = hot_pixel_profile_for_snapshot(snapshot).ok();
        let assessment =
            hot_pixel_report_assessment(report, snapshot.hot_pixel.requested_generation());
        let awaiting = snapshot.hot_pixel.is_running();
        let calibrated = &self.calibrated_recording;
        let calibrated_active = calibrated.is_active();
        let start_reason = if calibrated_active {
            Some(
                "Calibrate and Record is active. Use Cancel Calibration Flow to stop it."
                    .to_string(),
            )
        } else {
            hot_pixel_start_reason(snapshot)
        };
        let calibrate_reason = if calibrated_active {
            Some("Calibrate and Record is already running.".to_string())
        } else if awaiting {
            Some(
                "Stop the active hot-pixel baseline before starting Calibrate and Record."
                    .to_string(),
            )
        } else {
            start_reason.clone()
        };
        let calibrated_copy = calibrated_recording_copy(calibrated);
        let calibrated_color = calibrated_recording_color(calibrated, palette);
        let selectable = assessment.is_selectable();
        let selected_count = self.hot_pixel.selection.len();
        let apply_reason = if calibrated_active {
            Some(
                "Calibrate and Record owns the camera configuration request. Apply Selected Mask stays unavailable."
                    .to_string(),
            )
        } else {
            hot_pixel_apply_reason(
                snapshot,
                &self.controller,
                self.hot_pixel.review,
                &self.hot_pixel.selection,
                &assessment,
            )
        };
        let assessment_copy = hot_pixel_assessment_copy(&assessment, profile);
        let assessment_color = hot_pixel_assessment_color(&assessment, palette);
        let calibration = &snapshot.hot_pixel_calibration;
        let calibration_copy = hot_pixel_calibration_status_copy(calibration.status());
        let calibration_color = hot_pixel_calibration_status_color(calibration.status(), palette);
        let title = profile.map_or_else(
            || "Hot-pixel check: mask profile unavailable".to_owned(),
            |profile| {
                format!(
                    "Hot-pixel check: {} × {}, {}-slot {}-word mask",
                    profile.mask.sensor_width,
                    profile.mask.sensor_height,
                    profile.mask.maximum_entries,
                    profile.mask.word_count
                )
            },
        );
        let mut card = card(title, palette)
            .debug_selector(|| "dc-hot-pixel-card".into())
            .child(caption_text(
                "Counts events per pixel over a bounded idle window and ranks candidates. It never changes the sensor or auto-fills the mask. Preview, recording and Rerun stay independent.",
                palette,
            ));
        if let Some(profile) = profile {
            card = card.child(responsive_row(
                "Mask profile",
                "dc-hot-pixel-profile",
                hot_pixel_profile_summary(profile),
                palette,
            ));
        }
        let mut actions = crate::ui_design::action_row();
        let pause_note = calibrated_active.then_some(
            "Manual baseline actions pause while Calibrate and Record owns the camera session.",
        );
        if !calibrated_active {
            if awaiting {
                actions = actions.child(
                    action_button(
                        "dc-hot-pixel-stop",
                        "Stop Check",
                        palette,
                        cx.listener(|this, _, _, cx| this.stop_hot_pixel_baseline(cx)),
                        true,
                    )
                    .debug_selector(|| "dc-hot-pixel-stop".into()),
                );
            } else {
                actions = actions.child(
                    primary_action_button_with_reason(
                        "dc-hot-pixel-start",
                        "Check Hot Pixels",
                        "Check Hot Pixels over a bounded idle baseline",
                        palette,
                        cx.listener(|this, _, _, cx| this.start_hot_pixel_baseline(cx)),
                        start_reason.is_none(),
                        start_reason.clone(),
                    )
                    .debug_selector(|| "dc-hot-pixel-start".into()),
                );
            }
        }
        actions = actions
            .child(
                action_button(
                    "dc-hot-pixel-clear",
                    "Clear Selection",
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.hot_pixel.clear_selection();
                        this.message = this.hot_pixel.message.clone();
                        cx.notify();
                    }),
                    !self.hot_pixel.selection.is_empty(),
                )
                .debug_selector(|| "dc-hot-pixel-clear".into()),
            )
            .child(
                action_button(
                    "dc-hot-pixel-copy",
                    "Copy Detection Summary",
                    palette,
                    cx.listener(|this, _, _, cx| this.copy_hot_pixel_summary(cx)),
                    report.is_some(),
                )
                .debug_selector(|| "dc-hot-pixel-copy".into()),
            );
        card = card
            .when_some(pause_note, |card, note| {
                card.child(caption_text(note, palette))
            })
            .child(actions);
        if let Some(reason) = start_reason.as_ref()
            && !awaiting
        {
            card = card.child(caption_with_color(
                format!("Check Hot Pixels unavailable: {reason}"),
                palette.warning,
            ));
        }
        if let Some(error) = snapshot.hot_pixel.failure_message()
            && snapshot
                .hot_pixel
                .latest_report
                .as_ref()
                .is_none_or(|report| report.generation != snapshot.hot_pixel.requested_generation())
        {
            card = card.child(caption_with_color(
                format!("Baseline command error: {error}"),
                palette.danger,
            ));
        }
        card = card.child(
            div()
                .id("dc-hot-pixel-status")
                .debug_selector(|| "dc-hot-pixel-status".into())
                .role(gpui::Role::Status)
                .aria_label(assessment_copy.clone())
                .child(caption_with_color(assessment_copy, assessment_color)),
        );
        if !self.hot_pixel.message.is_empty() {
            card = card.child(
                div()
                    .id("dc-hot-pixel-workflow-message")
                    .debug_selector(|| "dc-hot-pixel-workflow-message".into())
                    .role(gpui::Role::Status)
                    .aria_label(self.hot_pixel.message.clone())
                    .child(caption_text(self.hot_pixel.message.clone(), palette)),
            );
        }

        card = card
            .child(section_label("Session calibration", palette))
            .child(
                div()
                    .id("dc-hot-pixel-calibration-status")
                    .debug_selector(|| "dc-hot-pixel-calibration-status".into())
                    .role(gpui::Role::Status)
                    .aria_label(calibration_copy.clone())
                    .child(caption_with_color(calibration_copy, calibration_color)),
            );
        if let Some(record) = calibration.record() {
            let slot_list = record
                .selected_slots
                .iter()
                .take(8)
                .map(|slot| format!("slot {} ({}, {})", slot.slot, slot.x, slot.y))
                .collect::<Vec<_>>()
                .join(", ");
            let slot_suffix = if record.selected_slots.len() > 8 {
                format!(" … +{} more", record.selected_slots.len() - 8)
            } else {
                String::new()
            };
            let session_copy = match record.reopened_session_generation {
                Some(reopened) => format!(
                    "applied in session {}, reopened as session {reopened}",
                    record.applied_session_generation
                ),
                None => format!("applied in session {}", record.applied_session_generation),
            };
            let verification_copy = match calibration.current_post_mask_report() {
                Some(report) => format!("generation {} (current)", report.generation),
                None => "Unavailable: no post-mask report".to_owned(),
            };
            card = card
                .child(responsive_row(
                    "Calibration request",
                    "dc-hot-pixel-calibration-request",
                    format!(
                        "request #{}, {} selected slot(s)",
                        record.configuration_request_id,
                        record.selected_slots.len()
                    ),
                    palette,
                ))
                .child(responsive_row(
                    "Camera session",
                    "dc-hot-pixel-calibration-session",
                    session_copy,
                    palette,
                ))
                .child(responsive_row(
                    "Applied mask words",
                    "dc-hot-pixel-calibration-mask",
                    format!("{} exact word(s) retained", record.applied_mask_words.len()),
                    palette,
                ))
                .child(responsive_row(
                    "Post-mask verification",
                    "dc-hot-pixel-calibration-verification",
                    verification_copy,
                    palette,
                ));
            if !slot_list.is_empty() {
                card = card.child(responsive_row(
                    "Selected slots",
                    "dc-hot-pixel-calibration-slots",
                    format!("{slot_list}{slot_suffix}"),
                    palette,
                ));
            }
        }

        if let Some(report) = report {
            if report.status == wire::HotPixelBaselineStatus::Completed {
                let window_label = if matches!(assessment, HotPixelReportAssessment::Stale { .. }) {
                    "Previous completed window (stale)"
                } else {
                    "Bounded window"
                };
                card = card
                    .child(section_label(window_label, palette))
                    .child(responsive_row(
                        "Window",
                        "dc-hot-pixel-window",
                        format!(
                            "{} (sensor clock)",
                            ui_design::format_duration(Some(
                                ui_design::DurationInput::Microseconds(u128::from(
                                    report.window_duration_us
                                ))
                            ))
                        ),
                        palette,
                    ))
                    .child(responsive_row(
                        "Sampled events",
                        "dc-hot-pixel-sampled",
                        ui_design::format_count(
                            Some(report.sampled_event_count),
                            ui_design::CountUnit::Events,
                        ),
                        palette,
                    ))
                    .child(responsive_row(
                        "Median pixel rate",
                        "dc-hot-pixel-median",
                        ui_design::format_rate_hz(Some(report.median_rate_hz)),
                        palette,
                    ))
                    .child(responsive_row(
                        "Threshold rate",
                        "dc-hot-pixel-threshold",
                        format!(
                            "{} ({} × median)",
                            ui_design::format_rate_hz(Some(report.threshold_rate_hz)),
                            report.profile.active().map_or_else(
                                || "profile-unavailable".to_owned(),
                                |profile| profile.detection.median_multiplier.to_string()
                            )
                        ),
                        palette,
                    ))
                    .child(responsive_row(
                        "Candidates captured",
                        "dc-hot-pixel-candidate-count",
                        format!(
                            "{} of {} qualifying",
                            ui_design::format_count(
                                Some(u64::from(report.candidate_count)),
                                ui_design::CountUnit::None
                            ),
                            ui_design::format_count(
                                Some(
                                    u64::from(report.candidate_count)
                                        + u64::from(report.overflow_count)
                                ),
                                ui_design::CountUnit::None
                            )
                        ),
                        palette,
                    ))
                    .child(responsive_row(
                        "Beyond candidate slots",
                        "dc-hot-pixel-overflow",
                        format!(
                            "{} beyond {}",
                            ui_design::format_count(
                                Some(u64::from(report.overflow_count)),
                                ui_design::CountUnit::None
                            ),
                            report.profile.active().map_or_else(
                                || "the detection profile".to_owned(),
                                |profile| profile.detection.candidate_limit.to_string()
                            )
                        ),
                        palette,
                    ));
                if let Some(dominant) = report.candidates.first() {
                    let share = hot_pixel_dominant_share(report).unwrap_or(0.0) * 100.0;
                    let multiple = if report.median_rate_hz > 0.0 {
                        dominant.rate_hz / report.median_rate_hz
                    } else {
                        0.0
                    };
                    card = card
                        .child(responsive_row(
                            "Dominant pixel",
                            "dc-hot-pixel-dominant",
                            format!(
                                "({}, {}), {}, {}, {:.1} × median",
                                dominant.x,
                                dominant.y,
                                ui_design::format_count(
                                    Some(dominant.event_count),
                                    ui_design::CountUnit::Events
                                ),
                                ui_design::format_rate_hz(Some(dominant.rate_hz)),
                                multiple
                            ),
                            palette,
                        ))
                        .child(responsive_row(
                            "Dominant pixel share",
                            "dc-hot-pixel-dominant-share",
                            format!("{share:.3}% of sampled events"),
                            palette,
                        ));
                }
                if report.overflow_count > 0 {
                    let candidate_limit = report.profile.active().map_or_else(
                        || "the detection profile".to_owned(),
                        |profile| profile.detection.candidate_limit.to_string(),
                    );
                    card = card.child(caption_with_color(
                        format!(
                            "{} qualifying pixels were beyond the {} captured candidate slots. A mask cannot cover them. The report is not a complete defect list.",
                            ui_design::format_count(
                                Some(u64::from(report.overflow_count)),
                                ui_design::CountUnit::None
                            ),
                            candidate_limit
                        ),
                        palette.warning,
                    ));
                }
            }

            if !report.candidates.is_empty() {
                card = card
                    .child(section_label("Ranked candidates", palette))
                    .child(caption_text(
                        "Select individual pixels only after review. Ordering is by descending event count. Unused mask slots stay zero.",
                        palette,
                    ));
                let mut candidates = div()
                    .id("dc-hot-pixel-candidates")
                    .w_full()
                    .min_w_0()
                    .max_h(rems(20.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1();
                for (index, candidate) in report.candidates.iter().enumerate() {
                    let selected = self
                        .hot_pixel
                        .selection
                        .contains(&(candidate.x, candidate.y));
                    let multiple = if report.median_rate_hz > 0.0 {
                        candidate.rate_hz / report.median_rate_hz
                    } else {
                        0.0
                    };
                    let share = if report.sampled_event_count == 0 {
                        0.0
                    } else {
                        candidate.event_count as f64 / report.sampled_event_count as f64 * 100.0
                    };
                    let label = format!(
                        "#{} ({}, {}), {}, {}, {:.1} × median, {:.3}% share",
                        index + 1,
                        candidate.x,
                        candidate.y,
                        ui_design::format_count(
                            Some(candidate.event_count),
                            ui_design::CountUnit::Events
                        ),
                        ui_design::format_rate_hz(Some(candidate.rate_hz)),
                        multiple,
                        share
                    );
                    let x = candidate.x;
                    let y = candidate.y;
                    candidates = candidates.child(
                        boolean_control(
                            format!("dc-hot-pixel-candidate-{index}"),
                            label,
                            selected,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                this.hot_pixel.toggle_candidate(x, y);
                                cx.notify();
                            }),
                            selectable,
                        )
                        .debug_selector(move || format!("dc-hot-pixel-candidate-{index}")),
                    );
                }
                card = card.child(candidates);
            }
        }

        card = card
            .child(section_label("Operator apply", palette))
            .child(boolean_control(
                "dc-hot-pixel-review",
                format!(
                    "I verified the active slot convention with a known pixel and reviewed the {selected_count} selected slot(s)."
                ),
                self.hot_pixel.review.is_confirmed(),
                palette,
                cx.listener(|this, _, _, cx| {
                    this.hot_pixel.review.toggle();
                    cx.notify();
                }),
                selectable && selected_count > 0,
            ))
            .child(
                primary_action_button_with_reason(
                    "dc-hot-pixel-apply",
                    "Apply Selected Mask",
                    "Apply the reviewed selected hot-pixel slots",
                    palette,
                    cx.listener(|this, _, _, cx| this.apply_hot_pixel_mask(cx)),
                    apply_reason.is_none(),
                    apply_reason.clone(),
                )
                .debug_selector(|| "dc-hot-pixel-apply".into()),
            )
            .when_some(apply_reason, |card, reason| {
                card.child(caption_with_color(
                    format!("Apply Selected Mask unavailable: {reason}"),
                    palette.warning,
                ))
            })
            .child(caption_text(
                format!(
                    "Submits the complete {}-word mask while recording is idle. {} A driver-call return is not hardware verification.",
                    profile.map_or_else(
                        || "profile-defined".to_owned(),
                        |profile| profile.mask.word_count.to_string()
                    ),
                    match profile.map(|profile| profile.mask.encoding) {
                        Some(PixelMaskEncoding::RowMajorCode { .. }) => {
                            "The native updater decodes row-major slot codes with a row flip;"
                        }
                        Some(PixelMaskEncoding::PackedCoordinateList) => {
                            "The active profile uses packed coordinate codes. Verify their orientation with a known pixel."
                        }
                        Some(PixelMaskEncoding::Bitmap) => {
                            "The active profile uses a bitmap mask. Verify its orientation with a known pixel."
                        }
                        Some(PixelMaskEncoding::Unsupported) | None => {
                            "No supported slot encoding is available;"
                        }
                    }
                ),
                palette,
            ));
        card = card
            .child(section_label("Calibrate before recording", palette))
            .child(caption_text(
                "Runs a bounded baseline, applies the reviewed or full ranked mask, reopens the camera, verifies the fresh session, then starts recording. Destination and context survive the reopen. Any failure stops before recording.",
                palette,
            ))
            .child(
                primary_action_button_with_reason(
                    "dc-hot-pixel-calibrate-record",
                    "Calibrate and Record",
                    "Calibrate the active mask, reopen, verify and start recording",
                    palette,
                    cx.listener(|this, _, _, cx| this.start_calibrated_recording(cx)),
                    calibrate_reason.is_none(),
                    calibrate_reason.clone(),
                )
                .debug_selector(|| "dc-hot-pixel-calibrate-record".into()),
            )
            .when(calibrated_active, |card| {
                card.child(
                    action_button(
                        "dc-hot-pixel-calibrate-cancel",
                        "Cancel Calibration Flow",
                        palette,
                        cx.listener(|this, _, _, cx| this.cancel_calibrated_recording(cx)),
                        true,
                    )
                    .debug_selector(|| "dc-hot-pixel-calibrate-cancel".into()),
                )
            })
            .when_some(calibrate_reason, |card, reason| {
                card.child(caption_with_color(
                    format!("Calibrate and Record unavailable: {reason}"),
                    palette.warning,
                ))
            })
            .child(
                div()
                    .id("dc-hot-pixel-calibrate-status")
                    .debug_selector(|| "dc-hot-pixel-calibrate-status".into())
                    .role(gpui::Role::Status)
                    .aria_label(calibrated_copy.clone())
                    .child(caption_with_color(calibrated_copy, calibrated_color)),
            );
        card
    }
}

impl Render for DeviceControlsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let snapshot = std::mem::take(&mut self.snapshot);
        let view = self.render_controls(&snapshot, window, cx);
        self.snapshot = snapshot;
        view
    }
}

impl DeviceControlsWindow {
    fn render_controls(
        &self,
        snapshot: &Snapshot,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement + use<> {
        let palette = crate::ui_design::Palette::for_appearance(window.appearance());
        let viewport = window.viewport_size();
        let wide = crate::ui_design::is_wide(viewport.width.into());
        let capabilities = snapshot.device_capabilities.as_ref();
        let configuration = self.controller.configuration();
        let writable = writes_allowed(snapshot);
        let lock_reason = sensor_write_lock_reason(snapshot);
        let pending = self.controller.pending_for_ui(snapshot);
        let can_edit_open_time = writable
            && pending.is_none()
            && !snapshot.pending_camera_reopen
            && self.controller.may_submit_after_result(snapshot)
            && capabilities.is_some_and(native_reopen_profile_available);
        let preset_availability = self.preset_availability();
        let (apply_availability, revert_availability) =
            sensor_action_availability(snapshot, &self.controller);
        let descriptor = |id| {
            capabilities
                .and_then(|caps| caps.attributes.iter().find(|attribute| attribute.id == id))
        };

        let mut threshold_bias_rows = Vec::new();
        let mut advanced_bias_rows = Vec::new();
        for (id, label) in BIAS_FIELDS {
            let current = configuration.and_then(|value| bias_value(value, id));
            let current = format_bias_draft(current);
            let bounds = capabilities.and_then(|caps| bias_bounds(caps, id));
            let raw_threshold_available =
                capabilities.is_some_and(|caps| raw_threshold_descriptor(caps, id).is_some());
            let raw_threshold_edit =
                self.show_expert_raw_thresholds && raw_threshold_available && bounds.is_none();
            let can_edit = id != wire::AttributeId::BiasDiff
                && writable
                && (bounds.is_some() || raw_threshold_edit)
                && configuration.is_some();
            let target = EditTarget::Bias(id);
            let editing = self.edit_session.is_editing(target);
            let shown = if editing {
                self.edit_session
                    .buffer_for(target)
                    .unwrap_or_default()
                    .to_owned()
            } else {
                current.clone()
            };
            let status = if raw_threshold_edit {
                "Expert raw code 0–255. Not a sensor-safe range.".to_string()
            } else {
                bias_control_status(id, descriptor(id), bounds, writable)
            };
            let row = div()
                .id(ElementId::Name(
                    format!("dc-bias-{}", id.raw_value()).into(),
                ))
                .debug_selector(move || format!("dc-bias-row-{}", id.raw_value()))
                .tab_index(0)
                .tab_stop(can_edit)
                .role(if editing {
                    gpui::Role::TextInput
                } else if can_edit {
                    gpui::Role::Button
                } else {
                    gpui::Role::Label
                })
                .aria_label(format!(
                    "{label} {}",
                    if raw_threshold_edit {
                        "expert raw register code editor"
                    } else if can_edit {
                        "editable raw bias register"
                    } else {
                        "read-only raw bias register"
                    }
                ))
                .aria_value(shown.clone())
                .when(can_edit && !editing, |row| {
                    row.aria_keyshortcuts("Enter Space")
                })
                .focus_visible(|style| style.border_color(rgb(palette.accent)))
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x_3()
                .gap_y_1()
                .py_1()
                .child(
                    div()
                        .debug_selector(move || format!("dc-bias-label-{}", id.raw_value()))
                        .min_w_0()
                        .flex_basis(gpui::rems(10.5))
                        .flex_shrink(1.)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label)
                        .child(caption_text(bias_semantics(id), palette)),
                )
                .child(
                    div()
                        .debug_selector(move || format!("dc-bias-value-{}", id.raw_value()))
                        .min_w(rems(7.5))
                        .flex_grow(1.)
                        .flex_shrink(1.)
                        .flex_basis(gpui::rems(10.))
                        .px_2()
                        .py_1()
                        .border(rems(0.0625))
                        .border_color(rgb(if editing {
                            palette.accent
                        } else {
                            palette.border
                        }))
                        .rounded_md()
                        .bg(rgb(palette.inset))
                        .child(shown),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_grow(1.)
                        .flex_shrink(1.)
                        .flex_basis(gpui::rems(14.))
                        .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(palette.secondary))
                        .child(status),
                );
            let row = bind_control_activation(
                row,
                can_edit && !editing,
                cx.listener(move |this, _, window, cx| {
                    if can_edit && !this.edit_session.is_editing(target) {
                        this.begin_edit(target, window, cx);
                    }
                }),
            );
            let shell = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(row);
            let shell = if editing {
                shell.child(action_button(
                    format!("dc-paste-bias-{}", id.raw_value()),
                    "Paste Value",
                    palette,
                    cx.listener(|this, _, _, cx| this.paste_edit(cx)),
                    true,
                ))
            } else {
                shell
            };
            if matches!(
                id,
                wire::AttributeId::BiasDiffOn | wire::AttributeId::BiasDiffOff
            ) {
                threshold_bias_rows.push(shell);
            } else {
                advanced_bias_rows.push(shell);
            }
        }

        let mask_row = |id: &'static str,
                        label: &'static str,
                        target: EditTarget,
                        words: Option<&Vec<u64>>,
                        this: &DeviceControlsWindow,
                        cx: &mut Context<'_, Self>,
                        palette: crate::ui_design::Palette,
                        writable: bool,
                        attribute: Option<&AttributeCapabilityDescriptor>| {
            let editing = this.edit_session.is_editing(target);
            let text = if editing {
                this.edit_session
                    .buffer_for(target)
                    .unwrap_or_default()
                    .to_owned()
            } else {
                words
                    .map(|values| join_mask_words(values))
                    .unwrap_or_else(|| "Unavailable".into())
            };
            let can_edit =
                writable && attribute.is_some_and(descriptor_live_writable) && words.is_some();
            let control_status = if words.is_some() {
                descriptor_control_status(attribute, writable)
            } else {
                "Camera configuration is unavailable".into()
            };
            let editor = div()
                .id(id)
                .tab_index(0)
                .tab_stop(can_edit)
                .role(if editing {
                    gpui::Role::TextInput
                } else {
                    gpui::Role::Button
                })
                .aria_label(format!("Edit {label}"))
                .aria_value(text.clone())
                .when(can_edit && !editing, |row| {
                    row.aria_keyshortcuts("Enter Space")
                })
                .focus_visible(|style| style.border_color(rgb(palette.accent)))
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_baseline()
                        .gap_x_3()
                        .gap_y_1()
                        .child(
                            div()
                                .min_w_0()
                                .flex_basis(gpui::rems(11.))
                                .flex_shrink(1.)
                                .font_weight(FontWeight::MEDIUM)
                                .child(format!("{label}: {} words", mask_length(target))),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_grow(1.)
                                .flex_shrink(1.)
                                .flex_basis(gpui::rems(16.))
                                .child(caption_text(control_status, palette)),
                        ),
                )
                .child(readable_value_box(
                    format!("{id}-raw"),
                    text.clone(),
                    palette,
                    editing,
                ));
            let editor = bind_control_activation(
                editor,
                can_edit && !editing,
                cx.listener(move |this, _, window, cx| {
                    if can_edit && !this.edit_session.is_editing(target) {
                        this.begin_edit(target, window, cx);
                    }
                }),
            );
            let actions = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    action_button(
                        format!("{id}-copy"),
                        "Copy Words",
                        palette,
                        cx.listener(move |this, _, _, cx| this.copy_mask(target, cx)),
                        words.is_some() || editing,
                    )
                    .debug_selector(move || format!("{id}-copy")),
                )
                .when(editing, |row| {
                    row.child(
                        action_button(
                            format!("{id}-paste"),
                            "Paste Words",
                            palette,
                            cx.listener(|this, _, _, cx| this.paste_edit(cx)),
                            true,
                        )
                        .debug_selector(move || format!("{id}-paste")),
                    )
                });
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .py_1()
                .child(editor)
                .child(actions)
                .when(editing, |row| {
                    row.child(caption_text(
                        "Type comma-separated u64 words. Enter validates. Esc cancels.",
                        palette,
                    ))
                })
        };

        let raw_thresholds_available = capabilities.is_some_and(|capabilities| {
            raw_threshold_descriptor(capabilities, wire::AttributeId::BiasDiffOn).is_some()
                || raw_threshold_descriptor(capabilities, wire::AttributeId::BiasDiffOff).is_some()
        });
        let mut switches = div().w_full().min_w_0().flex().flex_col().gap_2();
        if let Some(value) = configuration {
            for (id, label, current) in [
                (
                    wire::AttributeId::MaskIntersectionOnly,
                    "Mask intersection only",
                    value.mask_intersection_only,
                ),
                (
                    wire::AttributeId::EnableOutput,
                    "Sensor event output enabled",
                    value.enable_output,
                ),
            ] {
                let enabled = writable && descriptor(id).is_some_and(descriptor_live_writable);
                let is_on = current;
                let status = descriptor_control_status(descriptor(id), writable);
                switches = switches
                    .child(boolean_control(
                        format!("dc-flag-{}", id.raw_value()),
                        label,
                        is_on,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            if enabled {
                                this.change(cx, |configuration| match id {
                                    wire::AttributeId::MaskIntersectionOnly => {
                                        configuration.mask_intersection_only = !is_on
                                    }
                                    wire::AttributeId::EnableOutput => {
                                        configuration.enable_output = !is_on
                                    }
                                    _ => {}
                                });
                            }
                        }),
                        enabled,
                    ))
                    .child(caption_text(status, palette));
            }
        } else {
            switches = switches.child(caption_text(
                "Camera values load when a supported camera preview connects.",
                palette,
            ));
        }

        let mut bias_group = card("Live sensor settings", palette)
            .debug_selector(|| "dc-group-live".into())
            .child(caption_text(
                "Raw register codes. diff_on and diff_off are the normal edit path.",
                palette,
            ))
            .child(section_label("Thresholds", palette));
        if raw_thresholds_available {
            let raw_threshold_label = if self.show_expert_raw_thresholds {
                "Disable Expert Raw Entry"
            } else {
                "Enable Expert Raw Entry"
            };
            bias_group = bias_group.child(action_button(
                "dc-expert-raw-thresholds",
                raw_threshold_label,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.show_expert_raw_thresholds = !this.show_expert_raw_thresholds;
                    if !this.show_expert_raw_thresholds && this.edit_session.is_expert_raw_threshold() {
                        this.edit_session.close();
                        this.message = "Expert raw threshold editor closed. The uncommitted value was discarded.".into();
                    }
                    cx.notify();
                }),
                true,
            ));
            if self.show_expert_raw_thresholds {
                bias_group = bias_group.child(caption_text(
                    "Raw code 0–255. Not a sensor-safe range.",
                    palette,
                ));
            }
        } else {
            bias_group = bias_group.child(caption_text(
                "Expert raw entry is unavailable for this descriptor set.",
                palette,
            ));
        }
        for row in threshold_bias_rows {
            bias_group = bias_group.child(row);
        }
        let advanced_label = if self.show_advanced_biases {
            "Hide Advanced Biases"
        } else {
            "Show Advanced Biases"
        };
        bias_group = bias_group.child(disclosure(
            "dc-advanced-biases-disclosure",
            advanced_label.into(),
            self.show_advanced_biases,
            palette,
            cx.listener(|this, _, _, cx| {
                this.show_advanced_biases = !this.show_advanced_biases;
                cx.notify();
            }),
        ));
        if self.show_advanced_biases {
            bias_group = bias_group.child(caption_text(
                "Advanced registers stay read-only. No verified meaning or safe range.",
                palette,
            ));
            for row in advanced_bias_rows {
                bias_group = bias_group.child(row);
            }
        }
        let rationale_label = if self.show_sensor_rationale {
            "Hide Register Notes"
        } else {
            "About Raw Registers"
        };
        bias_group = bias_group
            .child(disclosure(
                "dc-rationale-disclosure",
                rationale_label.into(),
                self.show_sensor_rationale,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.show_sensor_rationale = !this.show_sensor_rationale;
                    cx.notify();
                }),
            ))
            .child(section_label("Live switches", palette))
            .child(switches);
        if self.show_sensor_rationale {
            bias_group = bias_group.child(caption_text(
                "The pinned native driver stores thresholds as unsigned raw register codes, not calibrated contrast. Driver-documented bounds are the normal edit path. Expert raw entry is opt-in and numeric only. A driver-call return is submitted, not verified applied or read back.",
                palette,
            ));
        }

        let masks_group = card("Sensor masks", palette)
            .debug_selector(|| "dc-group-masks".into())
            .child(caption_text(
                "Bit-word vectors, not a rectangle ROI. Scroll, copy or edit comma-separated u64 words.",
                palette,
            ))
            .child(mask_row(
                "dc-x-mask",
                "X mask",
                EditTarget::XMask,
                configuration.map(|value| &value.x_mask),
                self,
                cx,
                palette,
                writable,
                descriptor(wire::AttributeId::XMask),
            ))
            .child(mask_row(
                "dc-y-mask",
                "Y mask",
                EditTarget::YMask,
                configuration.map(|value| &value.y_mask),
                self,
                cx,
                palette,
                writable,
                descriptor(wire::AttributeId::YMask),
            ))
            .child(mask_row(
                "dc-pixel-mask",
                "Pixel mask",
                EditTarget::PixelMask,
                configuration.map(|value| &value.pixel_mask),
                self,
                cx,
                palette,
                writable,
                descriptor(wire::AttributeId::PixelMask),
            ));

        let hot_pixels = self.hot_pixel_card(snapshot, palette, cx);

        let reopen_availability = if !capabilities.is_some_and(native_reopen_profile_available) {
            Some(format!(
                "Open-time editors require the native EVK4 driver {DRIVER_VERSION} descriptor set."
            ))
        } else if pending.is_some() || snapshot.pending_camera_reopen {
            Some("Wait for the pending camera configuration or reconnect.".to_string())
        } else if !writable {
            Some(
                lock_reason.clone().unwrap_or_else(|| {
                    "Open-time edits need a live camera and idle recording.".into()
                }),
            )
        } else {
            None
        };
        let mut open_time = card("Open-time settings and reconnect", palette)
            .debug_selector(|| "dc-group-open-time".into())
            .child(caption_text(
                "Reconnect applies these settings to the same camera. Recording must be stopped.",
                palette,
            ));
        if let Some(message) = reopen_availability.as_ref() {
            open_time = open_time.child(caption_with_color(
                format!("Open-time edits unavailable: {message}"),
                palette.warning,
            ));
        }
        if let Some(value) = configuration {
            let trigger_supported = capabilities.is_some_and(|caps| {
                native_reopen_descriptor(caps, wire::AttributeId::EnableExternalTrigger).is_some()
            });
            let trigger_enabled = can_edit_open_time && trigger_supported;
            let trigger_target = !value.enable_external_trigger;
            let trigger_status = if trigger_enabled {
                "Open-time only. Applies after Reconnect Camera.".to_string()
            } else if !trigger_supported {
                "External trigger input is unavailable for this descriptor set.".to_string()
            } else {
                reopen_availability
                    .clone()
                    .unwrap_or_else(|| "External trigger input is unavailable.".into())
            };
            open_time = open_time
                .child(section_label("External trigger input", palette))
                .child(boolean_control(
                    "dc-open-trigger",
                    "Enable external trigger input",
                    value.enable_external_trigger,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        this.change(cx, |configuration| {
                            configuration.enable_external_trigger = trigger_target
                        });
                    }),
                    trigger_enabled,
                ))
                .child(caption_text(trigger_status, palette));
            let clock_supported = capabilities.is_some_and(|caps| {
                native_reopen_descriptor(caps, wire::AttributeId::Clock).is_some()
            });
            let clock_enabled = can_edit_open_time && clock_supported;
            let mut clock_choices = div()
                .id("dc-open-clock-choices")
                .role(gpui::Role::Group)
                .aria_label("Camera clock source")
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .gap_2();
            for (clock, label, id) in [
                (
                    wire::ClockValue::Internal,
                    "Internal clock",
                    "dc-clock-internal",
                ),
                (
                    wire::ClockValue::InternalWithOutputEnabled,
                    "Internal + 1 MHz sync output",
                    "dc-clock-sync-output",
                ),
                (
                    wire::ClockValue::External,
                    "External clock",
                    "dc-clock-external",
                ),
            ] {
                let selected = value.clock == clock;
                clock_choices = clock_choices.child(
                    action_button(
                        id,
                        format!("{} {label}", if selected { "✓" } else { "○" }),
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.change(cx, |configuration| configuration.clock = clock);
                        }),
                        clock_enabled,
                    )
                    .debug_selector(move || id.to_owned()),
                );
            }
            let clock_status = if clock_enabled {
                "Requested clock source. Applies after Reconnect Camera.".to_string()
            } else if !clock_supported {
                "Clock source is unavailable for this descriptor set.".to_string()
            } else {
                reopen_availability
                    .clone()
                    .unwrap_or_else(|| "Clock source is unavailable.".into())
            };
            open_time = open_time
                .child(section_label("Clock source", palette))
                .child(clock_choices)
                .child(caption_text(clock_status, palette))
                .child(caption_text(
                    "The 1 MHz sync output is not a programmable Trigger Out.",
                    palette,
                ));
            let rate_supported = capabilities.is_some_and(|caps| {
                native_reopen_descriptor(caps, wire::AttributeId::RateLimiter).is_some()
            });
            let erc_enabled = can_edit_open_time && rate_supported;
            let editing_period = self.edit_session.is_editing(EditTarget::RatePeriod);
            let editing_maximum = self.edit_session.is_editing(EditTarget::RateMaximum);
            let period_text = if editing_period {
                self.edit_session
                    .buffer_for(EditTarget::RatePeriod)
                    .unwrap_or_default()
                    .to_owned()
            } else {
                value.rate_limiter.as_ref().map_or_else(
                    || "Not set".to_owned(),
                    |rate| format!("{} µs", rate.reference_period_us),
                )
            };
            let maximum_text = if editing_maximum {
                self.edit_session
                    .buffer_for(EditTarget::RateMaximum)
                    .unwrap_or_default()
                    .to_owned()
            } else {
                value.rate_limiter.as_ref().map_or_else(
                    || "Not set".to_owned(),
                    |rate| rate.maximum_events_per_period.to_string(),
                )
            };
            open_time =
                open_time
                    .child(section_label("Event rate control", palette))
                    .child(responsive_row(
                        "Reference period",
                        "dc-erc-period",
                        readable_value_box(
                            "dc-erc-period".into(),
                            period_text,
                            palette,
                            editing_period,
                        ),
                        palette,
                    ))
                    .child(action_button(
                        "dc-erc-period-edit",
                        "Edit Period",
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.begin_edit(EditTarget::RatePeriod, window, cx);
                        }),
                        erc_enabled && !editing_period,
                    ))
                    .child(responsive_row(
                        "Event limit",
                        "dc-erc-maximum",
                        readable_value_box(
                            "dc-erc-maximum".into(),
                            maximum_text,
                            palette,
                            editing_maximum,
                        ),
                        palette,
                    ))
                    .child(action_button(
                        "dc-erc-maximum-edit",
                        "Edit Limit",
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.begin_edit(EditTarget::RateMaximum, window, cx);
                        }),
                        erc_enabled && !editing_maximum,
                    ))
                    .child(div().w_full().min_w_0().flex().flex_wrap().gap_2().child(
                        action_button(
                            "dc-erc-disable",
                            "Disable ERC",
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.change(cx, |configuration| configuration.rate_limiter = None);
                            }),
                            erc_enabled && value.rate_limiter.is_some(),
                        ),
                    ));
            let rate_note = if !rate_supported {
                "Event rate control is unavailable for this descriptor set.".to_string()
            } else if !can_edit_open_time {
                reopen_availability
                    .clone()
                    .unwrap_or_else(|| "Event rate control is unavailable.".into())
            } else if value.rate_limiter.is_none() {
                "No event rate limit is set. Edit a period or limit to enable it.".to_string()
            } else {
                "Period 1–200 µs. The event limit fits a 22-bit register.".to_string()
            };
            open_time = open_time.child(caption_text(rate_note, palette));
            if editing_period || editing_maximum {
                open_time = open_time.child(caption_text(
                    "Type digits. Enter validates. Esc cancels.",
                    palette,
                ));
            }
            let reconnect = reconnect_availability(snapshot, &self.controller);
            let reconnect_reason = reconnect.reason().map(str::to_owned);
            open_time = open_time.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pt_2()
                    .child(
                        primary_action_button_with_reason(
                            "dc-apply-and-reconnect",
                            "Reconnect Camera",
                            "Reconnect Camera",
                            palette,
                            cx.listener(|this, _, _, cx| this.apply_reopen(cx)),
                            reconnect.is_ready(),
                            reconnect_reason.clone(),
                        )
                        .debug_selector(|| "dc-apply-and-reconnect".into()),
                    )
                    .when_some(reconnect_reason, |bar, reason| {
                        bar.child(caption_text(
                            format!("Reconnect unavailable: {reason}"),
                            palette,
                        ))
                    }),
            );
        } else {
            open_time = open_time.child(caption_text(
                "Open-time settings load with a live camera descriptor set.",
                palette,
            ));
        }

        let mut diagnostics = card("Diagnostics", palette)
            .debug_selector(|| "dc-group-diagnostics".into())
            .child(caption_text(
                "Descriptor and host-shadow values, not device readback.",
                palette,
            ));
        if let Some(capabilities) = capabilities {
            diagnostics = diagnostics
                .child(responsive_row(
                    "Driver",
                    "dc-diagnostic-driver",
                    format!(
                        "{} {}",
                        capabilities.driver_name, capabilities.driver_version
                    ),
                    palette,
                ))
                .child(responsive_row(
                    "Model",
                    "dc-diagnostic-model",
                    device_model_label(capabilities.model),
                    palette,
                ))
                .child(responsive_row(
                    "Sensor",
                    "dc-diagnostic-sensor",
                    format!(
                        "{}×{} schema {}",
                        capabilities.width,
                        capabilities.height,
                        capabilities.configuration_schema_version
                    ),
                    palette,
                ))
                .child(responsive_row(
                    "Readback",
                    "dc-diagnostic-readback",
                    readback_mode_label(capabilities.readback_mode),
                    palette,
                ));
            let details_label = if self.show_diagnostics_details {
                "Hide Device Details"
            } else {
                "Show Device Details"
            };
            diagnostics = diagnostics.child(disclosure(
                "dc-diagnostics-disclosure",
                details_label.into(),
                self.show_diagnostics_details,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.show_diagnostics_details = !this.show_diagnostics_details;
                    cx.notify();
                }),
            ));
            if self.show_diagnostics_details {
                diagnostics = diagnostics.child(section_label("Sensor attributes", palette));
                for id in [
                    wire::AttributeId::DeviceSerial,
                    wire::AttributeId::DeviceName,
                    wire::AttributeId::Connection,
                    wire::AttributeId::TemperatureCelsius,
                    wire::AttributeId::Illuminance,
                ] {
                    if let Some(attribute) = descriptor(id) {
                        diagnostics = diagnostics.child(readable_value_box(
                            format!("dc-descriptor-{}", id.raw_value()),
                            format!(
                                "{}, readable={}, live value unavailable",
                                attribute.field_path, attribute.readable
                            ),
                            palette,
                            false,
                        ));
                    }
                }
                diagnostics = diagnostics.child(section_label("Transport attributes", palette));
                let active_transport = snapshot
                    .configuration_state
                    .as_ref()
                    .map(|state| &state.transport);
                for id in TRANSPORT_FIELDS {
                    if let Some(attribute) = descriptor(id) {
                        let active = active_transport
                            .and_then(|values| transport_value(values, id))
                            .unwrap_or_else(|| "Unavailable".into());
                        diagnostics = diagnostics
                            .child(readable_value_box(
                                format!("dc-transport-{}", id.raw_value()),
                                format!(
                                    "ID {}, {}, host shadow {}",
                                    attribute.id.raw_value(),
                                    attribute.field_path,
                                    active
                                ),
                                palette,
                                false,
                            ))
                            .child(caption_text(
                                format!(
                                    "Unit {:?}, {:?}, default {}",
                                    attribute.unit,
                                    attribute.change_mode,
                                    format_descriptor_default(attribute)
                                ),
                                palette,
                            ));
                    }
                }
                diagnostics = diagnostics.child(
                    action_button(
                        "dc-diagnostics-copy",
                        "Copy Diagnostics",
                        palette,
                        cx.listener(|this, _, _, cx| this.copy_diagnostics(cx)),
                        diagnostics_text(snapshot).is_some(),
                    )
                    .debug_selector(|| "dc-diagnostics-copy".into()),
                );
            }
        } else {
            diagnostics = diagnostics.child(caption_text(
                "Diagnostics load with a live camera descriptor set.",
                palette,
            ));
        }

        let display = self.display_controller.configuration();
        let display_pending = self.display_controller.pending_for_ui(snapshot);
        let display_available =
            snapshot.phase == Phase::Running && snapshot.configuration_state.is_some();
        let display_can_apply = display_available
            && self.display_controller.dirty()
            && display_pending.is_none()
            && self.display_controller.may_submit_after_result(snapshot);
        let display_can_revert = self.display_controller.dirty() && display_pending.is_none();
        let display_apply_reason = if display_can_apply {
            None
        } else if !display_available {
            Some("Start a camera preview to change display settings.".to_string())
        } else if display_pending.is_some() {
            Some("Waiting for the camera to confirm display settings.".to_string())
        } else if !self.display_controller.may_submit_after_result(snapshot) {
            Some("A matching driver-call return is required first.".to_string())
        } else {
            Some("No display changes to apply.".to_string())
        };
        let display_revert_reason = if display_can_revert {
            None
        } else if display_pending.is_some() {
            Some("Waiting for the camera to confirm display settings.".to_string())
        } else {
            Some("No display changes to revert.".to_string())
        };
        let mut display_group = card("Preview display", palette)
            .debug_selector(|| "dc-group-display".into())
            .child(caption_text(
                "Preview display settings. Sensor readings and recordings stay unchanged.",
                palette,
            ));
        if let Some(settings) = display {
            if let Some(reason) = display_apply_reason.as_ref() {
                display_group = display_group.child(caption_with_color(
                    format!("Apply Display unavailable: {reason}"),
                    palette.warning,
                ));
            }
            if let Some(reason) = display_revert_reason.as_ref() {
                display_group = display_group.child(caption_with_color(
                    format!("Revert Display unavailable: {reason}"),
                    palette.warning,
                ));
            }
            let mut mode_choices = div()
                .id("display-mode-choices")
                .role(gpui::Role::Group)
                .aria_label("Display mode")
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .gap_2();
            for (mode, label, id) in [
                (wire::DisplayMode::Manual, "Manual", "display-mode-manual"),
                (
                    wire::DisplayMode::Automatic,
                    "Automatic",
                    "display-mode-automatic",
                ),
            ] {
                let selected = settings.display_mode == mode;
                mode_choices = mode_choices.child(action_button(
                    id,
                    format!("{} {label}", if selected { "✓" } else { "○" }),
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        this.display_controller.stage(|draft| draft.display_mode = mode);
                        this.message = format!("{label} display mode staged. Use Apply Display to request it from the worker.");
                        cx.notify();
                    }),
                    display_available && display_pending.is_none(),
                ));
            }
            display_group = display_group
                .child(section_label("Display mode", palette))
                .child(mode_choices);
            let mut preset_choices = div()
                .id("display-preset-choices")
                .role(gpui::Role::Group)
                .aria_label("Display preset")
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .gap_2();
            for (preset, label, id, policy, window_ms) in [
                (
                    wire::DisplayPreset::Balanced,
                    "Balanced",
                    "display-preset-balanced",
                    "5–500 ms, 5k events",
                    50,
                ),
                (
                    wire::DisplayPreset::Detail,
                    "Detail",
                    "display-preset-detail",
                    "5–250 ms, 2.5k events",
                    25,
                ),
                (
                    wire::DisplayPreset::Context,
                    "Context",
                    "display-preset-context",
                    "10–1,000 ms, 7.5k events",
                    100,
                ),
            ] {
                let selected = settings.display_preset == preset;
                preset_choices = preset_choices.child(
                    action_button(
                        id,
                        format!("{} {label} ({policy})", if selected { "✓" } else { "○" }),
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.display_controller.stage(|draft| {
                                draft.display_preset = preset;
                                draft.accumulation_ms = window_ms;
                            });
                            this.message = format!("{label} display policy staged. Use Apply Display to request it from the worker.");
                            cx.notify();
                        }),
                        display_available && display_pending.is_none(),
                    )
                    .debug_selector(move || id.to_owned()),
                );
            }
            display_group = display_group
                .child(section_label("Display policy", palette))
                .child(preset_choices)
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(primary_action_button_with_reason(
                            "display-apply",
                            "Apply Display",
                            "Apply Display Settings",
                            palette,
                            cx.listener(|this, _, _, cx| this.apply_display(cx)),
                            display_can_apply,
                            display_apply_reason.clone(),
                        ))
                        .child(action_button_with_reason(
                            "display-revert",
                            "Revert Display Changes",
                            "Revert Display Changes",
                            palette,
                            cx.listener(|this, _, _, cx| {
                                if let Err(error) = this.display_controller.revert() {
                                    this.display_controller.set_error(error);
                                }
                                cx.notify();
                            }),
                            display_can_revert,
                            display_revert_reason.clone(),
                        )),
                );
            let status = if display_pending.is_some() {
                "Waiting for the camera to confirm display settings…".to_owned()
            } else if self.display_controller.submitted_request().is_some() {
                "Display settings submitted. Device values are not verified.".to_owned()
            } else {
                "Display settings are confirmed for this session. Device values are not verified."
                    .to_owned()
            };
            display_group = display_group.child(
                div()
                    .id("display-status")
                    .debug_selector(|| "display-status".into())
                    .role(gpui::Role::Status)
                    .aria_label(status.clone())
                    .child(caption_text(status, palette)),
            );
            if let Some(error) = self.display_controller.error() {
                display_group =
                    display_group.child(caption_with_color(error.to_owned(), palette.danger));
            }
        } else {
            display_group = display_group.child(caption_text(
                "Start a camera preview to change display settings.",
                palette,
            ));
        }

        let defaults_summary = capabilities
            .map(|caps| {
                let configuration = default_configuration_from_descriptors(caps);
                format!(
                    "Masks X/Y/pixel {} / {} / {} words. Output {}. Biases unchanged.",
                    configuration.x_mask.len(),
                    configuration.y_mask.len(),
                    configuration.pixel_mask.len(),
                    configuration.enable_output
                )
            })
            .unwrap_or_else(|| "No suggested defaults are available for this camera.".into());
        let defaults_reason = if !writable {
            lock_reason
                .clone()
                .or_else(|| Some("Start a camera preview with recording stopped.".into()))
        } else if pending.is_some() {
            Some("Wait for the pending camera operation.".into())
        } else if capabilities.is_none() {
            Some("Camera descriptors are unavailable.".into())
        } else {
            None
        };
        let preset_available = preset_availability.is_ok();
        let preset_error = preset_availability.err();
        let presets = card("Presets and defaults", palette)
            .debug_selector(|| "dc-group-presets".into())
            .child(caption_text(
                "Save, load or stage a draft. Nothing reaches the camera until you apply.",
                palette,
            ))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        action_button(
                            "dc-preset-save",
                            "Save Preset…",
                            palette,
                            cx.listener(|this, _, window, cx| this.save_preset(window, cx)),
                            preset_available,
                        )
                        .debug_selector(|| "dc-preset-save".into()),
                    )
                    .child(
                        action_button(
                            "dc-preset-load",
                            "Load Preset…",
                            palette,
                            cx.listener(|this, _, window, cx| this.load_preset(window, cx)),
                            preset_available,
                        )
                        .debug_selector(|| "dc-preset-load".into()),
                    ),
            )
            .when_some(preset_error, |card, error| {
                card.child(caption_with_color(
                    format!("Preset actions unavailable: {error}"),
                    palette.warning,
                ))
            })
            .child(
                div()
                    .id("dc-preset-status")
                    .debug_selector(|| "dc-preset-status".into())
                    .role(gpui::Role::Status)
                    .aria_label(self.preset_state.message().to_owned())
                    .w_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .child(caption_text(
                        self.preset_state.message().to_owned(),
                        palette,
                    )),
            )
            .child(section_label("Suggested defaults", palette))
            .child(caption_text(defaults_summary, palette))
            .child(
                action_button(
                    "dc-stage-driver-defaults",
                    "Load Suggested Defaults",
                    palette,
                    cx.listener(|this, _, _, cx| this.stage_suggested_defaults(cx)),
                    defaults_reason.is_none(),
                )
                .debug_selector(|| "dc-stage-driver-defaults".into()),
            )
            .when_some(defaults_reason, |card, reason| {
                card.child(caption_with_color(
                    format!("Suggested defaults unavailable: {reason}"),
                    palette.warning,
                ))
            });

        let left = div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .flex_1()
            .child(bias_group)
            .child(masks_group)
            .child(hot_pixels);
        let right = div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .flex_1()
            .child(open_time)
            .child(presets)
            .child(display_group)
            .child(diagnostics);
        let groups = if wide {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_start()
                .gap_3()
                .child(left)
                .child(right)
        } else {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_3()
                .child(left)
                .child(right)
        };
        let status_message = if pending.is_some() {
            "Waiting for the camera to confirm the last change.".to_owned()
        } else if self.controller.submitted_request().is_some() {
            "The last change was submitted. Device values are not verified.".to_owned()
        } else {
            self.message.clone()
        };
        let status_has_error =
            self.controller.error().is_some() || snapshot.configuration_error.is_some();
        let status = self
            .controller
            .error()
            .or(snapshot.configuration_error.as_deref())
            .map(str::to_owned)
            .unwrap_or(status_message);
        let status_card = card("Apply status", palette)
            .debug_selector(|| "dc-status-card".into())
            .child(
                div()
                    .id("dc-status")
                    .debug_selector(|| "dc-status".into())
                    .role(gpui::Role::Status)
                    .aria_label(status.clone())
                    .w_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .child(caption_with_color(
                        status,
                        if status_has_error {
                            palette.danger
                        } else {
                            palette.secondary
                        },
                    )),
            );
        let header = div()
            .id("dc-header")
            .debug_selector(|| "dc-header".into())
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .px(rems(1.0))
            .pt(rems(1.0))
            .pb(rems(0.5))
            .flex()
            .flex_col()
            .gap(rems(0.25))
            .child(
                div()
                    .text_size(gpui::rems(ui_design::TITLE_TEXT_REM))
                    .line_height(gpui::rems(ui_design::TITLE_LINE_HEIGHT_REM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Camera controls"),
            )
            .child(caption_text(controls_scope_copy(), palette))
            .child(
                div()
                    .id("dc-write-state")
                    .debug_selector(|| "dc-write-state".into())
                    .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(if lock_reason.is_some() {
                        palette.warning
                    } else {
                        palette.secondary
                    }))
                    .child(lock_reason.as_ref().map_or_else(
                        || {
                            "Sensor writes available. Recording must be stopped to change them."
                                .to_string()
                        },
                        |reason| format!("Sensor writes locked: {reason}"),
                    )),
            );
        let footer_state = sensor_footer_state(snapshot, &self.controller);
        let mut footer_reasons = div().w_full().min_w_0().flex().flex_col().gap(rems(0.125));
        if apply_availability.reason().is_some()
            && apply_availability.reason() == revert_availability.reason()
        {
            footer_reasons = footer_reasons.child(
                caption_with_color(
                    format!(
                        "Apply and Revert unavailable: {}",
                        apply_availability.reason().unwrap_or_default()
                    ),
                    palette.warning,
                )
                .debug_selector(|| "dc-actions-reason".into()),
            );
        } else {
            if let Some(reason) = apply_availability.reason() {
                footer_reasons = footer_reasons.child(
                    caption_with_color(format!("Apply unavailable: {reason}"), palette.warning)
                        .debug_selector(|| "dc-apply-reason".into()),
                );
            }
            if let Some(reason) = revert_availability.reason() {
                footer_reasons = footer_reasons.child(
                    caption_with_color(format!("Revert unavailable: {reason}"), palette.warning)
                        .debug_selector(|| "dc-revert-reason".into()),
                );
            }
        }
        let footer = div()
            .id("dc-footer")
            .debug_selector(|| "dc-footer".into())
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(rems(0.25))
            .px(rems(1.0))
            .py(rems(0.625))
            .bg(rgb(palette.surface))
            .border_t(rems(0.0625))
            .border_color(rgb(palette.border))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(rems(0.5))
                    .child(
                        primary_action_button_with_reason(
                            "dc-apply",
                            "Apply",
                            "Apply sensor changes",
                            palette,
                            cx.listener(|this, _, _, cx| this.apply(cx)),
                            apply_availability.is_ready(),
                            apply_availability.reason().map(str::to_owned),
                        )
                        .debug_selector(|| "dc-apply".into()),
                    )
                    .child(
                        action_button_with_reason(
                            "dc-revert",
                            "Revert",
                            "Revert to Last Acknowledgement",
                            palette,
                            cx.listener(|this, _, _, cx| this.revert(cx)),
                            revert_availability.is_ready(),
                            revert_availability.reason().map(str::to_owned),
                        )
                        .debug_selector(|| "dc-revert".into()),
                    ),
            )
            .child(
                div()
                    .id("dc-footer-state")
                    .debug_selector(|| "dc-footer-state".into())
                    .child(caption_text(footer_state, palette)),
            )
            .child(footer_reasons);
        div()
            .id("device-controls-root")
            .debug_selector(|| "dc-root".into())
            .track_focus(&self.focus_handle)
            .tab_group()
            .tab_index(0)
            .role(gpui::Role::Group)
            .aria_label("Camera controls")
            .focus_visible(|style| style.border_color(rgb(palette.accent)))
            .border(rems(0.0625))
            .border_color(rgb(palette.border))
            .w(viewport.width)
            .h(viewport.height)
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(palette.background))
            .text_color(rgb(palette.text))
            .font_family("Helvetica")
            .text_size(gpui::rems(ui_design::BODY_TEXT_REM))
            .line_height(gpui::rems(ui_design::BODY_LINE_HEIGHT_REM))
            .child(header)
            .child(
                div()
                    .id("device-controls-scroll")
                    .debug_selector(|| "dc-scroll".into())
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(rems(1.0))
                    .py(rems(0.5))
                    .flex()
                    .flex_col()
                    .gap(rems(0.75))
                    .child(status_card)
                    .child(groups),
            )
            .child(footer)
            .on_key_down(cx.listener(|this, event, window, cx| this.on_key_down(event, window, cx)))
            .on_action(
                cx.listener(|_, _: &crate::app_menu::CloseWindow, window, _| {
                    window.remove_window();
                }),
            )
    }
}

fn card(title: impl Into<SharedString>, palette: crate::ui_design::Palette) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(rems(0.5))
        .p(px(12.))
        .bg(rgb(palette.surface))
        .border(rems(0.0625))
        .border_color(rgb(palette.border))
        .rounded_lg()
        .child(crate::design_controls::card_title(title))
}

fn bind_control_activation(
    control: gpui::Stateful<gpui::Div>,
    enabled: bool,
    activate: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    control.on_click(move |event, window, cx| {
        if enabled {
            activate(event, window, cx);
        }
    })
}

fn boolean_control(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    palette: crate::ui_design::Palette,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let control = div()
        .id(id)
        .tab_index(0)
        .tab_stop(enabled)
        .role(if enabled {
            gpui::Role::CheckBox
        } else {
            gpui::Role::Label
        })
        .aria_label(format!(
            "{label}: {}, {}",
            if checked { "On" } else { "Off" },
            if enabled { "editable" } else { "unavailable" }
        ))
        .aria_toggled(checked.into())
        .when(enabled, |control| control.aria_keyshortcuts("Enter Space"))
        .focus_visible(|style| style.border_color(rgb(palette.accent)))
        .min_h(rems(2.5))
        .px(rems(0.75))
        .py(rems(0.375))
        .border(rems(0.0625))
        .border_color(rgb(palette.border))
        .rounded_md()
        .bg(rgb(if enabled {
            palette.inset
        } else {
            palette.disabled
        }))
        .text_color(rgb(if enabled {
            palette.text
        } else {
            palette.disabled_text
        }))
        .when(enabled, |control| control.cursor_pointer())
        .child(format!("{} {label}", if checked { "☑" } else { "□" }));
    bind_control_activation(control, enabled, click)
}

fn action_button(
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    palette: crate::ui_design::Palette,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    action_button_with(
        id,
        label.clone(),
        label,
        palette,
        click,
        enabled,
        ui_design::CONTROL_MIN_HEIGHT_REM,
        None,
    )
}

fn action_button_with_reason(
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    aria_label: impl Into<gpui::SharedString>,
    palette: crate::ui_design::Palette,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    enabled: bool,
    disabled_reason: Option<String>,
) -> gpui::Stateful<gpui::Div> {
    action_button_with(
        id,
        label.into(),
        aria_label.into(),
        palette,
        click,
        enabled,
        ui_design::CONTROL_MIN_HEIGHT_REM,
        disabled_reason,
    )
}

fn primary_action_button_with_reason(
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    aria_label: impl Into<gpui::SharedString>,
    palette: crate::ui_design::Palette,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    enabled: bool,
    disabled_reason: Option<String>,
) -> gpui::Stateful<gpui::Div> {
    action_button_with(
        id,
        label.into(),
        aria_label.into(),
        palette,
        click,
        enabled,
        ui_design::PRIMARY_CONTROL_MIN_HEIGHT_REM,
        disabled_reason,
    )
}

#[allow(clippy::too_many_arguments)]
fn action_button_with(
    id: impl Into<ElementId>,
    label: gpui::SharedString,
    aria_label: gpui::SharedString,
    palette: crate::ui_design::Palette,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    enabled: bool,
    min_height: f32,
    disabled_reason: Option<String>,
) -> gpui::Stateful<gpui::Div> {
    let description = disabled_reason
        .unwrap_or_else(|| "Unavailable. See the control-group status for the reason.".into());
    let button = div()
        .id(id)
        .tab_index(0)
        .tab_stop(enabled)
        .role(if enabled {
            gpui::Role::Button
        } else {
            gpui::Role::Label
        })
        .aria_label(aria_label)
        .when(enabled, |button| button.aria_keyshortcuts("Enter Space"))
        .when(!enabled, |button| button.aria_description(description))
        .focus_visible(|style| style.border_color(rgb(palette.accent)))
        .min_h(rems(min_height))
        .min_w_0()
        .flex_shrink(1.)
        .px(rems(0.75))
        .py(rems(0.375))
        .border(rems(0.0625))
        .border_color(rgb(if enabled {
            palette.control_border
        } else {
            palette.border
        }))
        .rounded_md()
        .bg(rgb(if enabled {
            palette.inset
        } else {
            palette.disabled
        }))
        .text_color(rgb(if enabled {
            palette.text
        } else {
            palette.disabled_text
        }))
        .when(enabled, |button| button.cursor_pointer())
        .child(label);
    bind_control_activation(button, enabled, click)
}

pub fn open_window_task(
    supervisor: Supervisor,
    cx: &mut gpui::App,
) -> gpui::Task<gpui::Result<gpui::WindowHandle<DeviceControlsWindow>>> {
    crate::gpui_task::open_window_task(
        cx,
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::centered(
                None,
                size(px(940.), px(780.)),
                cx,
            ))),
            window_min_size: Some(size(px(620.), px(520.))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Camera controls".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        move |window, cx| cx.new(|cx| DeviceControlsWindow::new(supervisor, window, cx)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture_protocol::{
        HotPixelBaselineReport, HotPixelCandidateReport, HotPixelProfileState, Source,
        configuration::{CapabilityValue, Evk4DeviceCapabilities},
    };
    use crate::process_supervisor::HotPixelBaselineLifecycle;
    use gpui::TestAppContext;
    use native_stream_types::{HotPixelProfile, PixelMaskProfile};
    use sensor_presets::{PresetDriver, SensorPreset};
    use std::collections::BTreeSet;

    include!("sensor_preset_ui_tests.rs");

    fn press_and_release_keys(window_cx: &mut gpui::VisualTestContext, keys: &'static str) {
        for key in keys.split_whitespace() {
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            window_cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            window_cx.simulate_event(gpui::KeyUpEvent { keystroke });
            window_cx.update(|window, app| window.draw(app).clear(app));
        }
    }

    struct ActivationHarness {
        focus_handle: FocusHandle,
        action_count: usize,
        toggle: bool,
        edit_launch_count: usize,
        disabled_count: usize,
    }

    impl ActivationHarness {
        fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
            let focus_handle = cx.focus_handle();
            focus_handle.focus(window, cx);
            Self {
                focus_handle,
                action_count: 0,
                toggle: false,
                edit_launch_count: 0,
                disabled_count: 0,
            }
        }
    }

    impl Render for ActivationHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
            let palette = crate::ui_design::Palette::for_appearance(window.appearance());
            div()
                .id("device-controls-activation-test")
                .track_focus(&self.focus_handle)
                .tab_group()
                .tab_index(0)
                .flex()
                .flex_col()
                .child(
                    action_button(
                        "keyboard-action",
                        "Apply",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.action_count += 1;
                            cx.notify();
                        }),
                        true,
                    )
                    .debug_selector(|| "keyboard-action".into()),
                )
                .child(boolean_control(
                    "keyboard-toggle",
                    "Enable output",
                    self.toggle,
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.toggle = !this.toggle;
                        cx.notify();
                    }),
                    true,
                ))
                .child(bind_control_activation(
                    div()
                        .id("keyboard-edit-launch")
                        .tab_index(0)
                        .tab_stop(true)
                        .role(gpui::Role::Button)
                        .aria_label("Edit X mask")
                        .min_h(rems(2.25))
                        .child("Edit X mask"),
                    true,
                    cx.listener(|this, _, _, cx| {
                        this.edit_launch_count += 1;
                        cx.notify();
                    }),
                ))
                .child(
                    action_button(
                        "keyboard-disabled",
                        "Unavailable",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.disabled_count += 1;
                            cx.notify();
                        }),
                        false,
                    )
                    .debug_selector(|| "keyboard-disabled".into()),
                )
                .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "tab" {
                        if event.keystroke.modifiers.shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                        cx.stop_propagation();
                    }
                }))
        }
    }

    fn capabilities() -> Evk4DeviceCapabilities {
        configuration::evk4_device_capabilities("ui-test-descriptor", None).unwrap()
    }

    fn configuration_state(
        generation: u64,
        request_id: u64,
        acknowledged_request_id: u64,
        apply_status: wire::ApplyStatus,
    ) -> configuration::ConfigurationState {
        configuration::ConfigurationState {
            session_generation: generation,
            request_id,
            requested: DeviceSensorConfiguration::default(),
            current: None,
            current_origin: wire::ValueOrigin::Unknown,
            applied: None,
            applied_origin: wire::ValueOrigin::Unknown,
            apply_status,
            readback_mode: wire::ReadbackMode::Unavailable,
            acknowledged_request_id,
            transport: configuration::TransportOptions::default(),
            visualization: configuration::VisualizationSettings::default(),
            recording: configuration::RecordingState::default(),
            error: None,
        }
    }

    fn live_camera_snapshot(state: configuration::ConfigurationState) -> Snapshot {
        Snapshot {
            phase: Phase::Running,
            source: Some(Source::Camera),
            camera_ready: true,
            configuration_state: Some(state),
            ..Snapshot::default()
        }
    }

    fn camera_request_snapshot(
        state: configuration::ConfigurationState,
        acknowledged: DeviceSensorConfiguration,
        pending: Option<(u64, u64)>,
    ) -> Snapshot {
        let mut snapshot = live_camera_snapshot(state);
        snapshot.acknowledged_configuration = Some(acknowledged);
        snapshot.pending_configuration_request = pending;
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        snapshot
    }

    fn diagnostics_with_recording_phase(
        phase: Option<wire::RecordingPhase>,
    ) -> crate::capture_protocol::Diagnostics {
        crate::capture_protocol::Diagnostics {
            acquisition: crate::capture_protocol::AcquisitionDiagnostics {
                sensor_clock_us: None,
                total_events: None,
                positive_events: None,
                negative_events: None,
                total_rate_hz: None,
                positive_rate_hz: None,
                negative_rate_hz: None,
                backlog: None,
                dropped_packets: None,
                dropped_packets_available: false,
                delivery_latency_ms: None,
                driver_status_available: false,
                representative_window: None,
            },
            recording: crate::capture_protocol::RecordingDiagnostics {
                phase,
                path: None,
                bytes_written: None,
                events_written: None,
                triggers_written: None,
                queue_bytes: None,
                finalized: false,
                error: None,
                outcome: wire::RecordingOutcome::Unknown,
                raw_evidence: Default::default(),
                derived_mcap: Default::default(),
            },
            preview: crate::capture_protocol::PreviewDiagnostics {
                sequence: None,
                fps: None,
                accumulation_ms: None,
                paused: false,
                skipped_batches: None,
                processing_ms: None,
                display_adjustment: None,
            },
            visualization: crate::capture_protocol::VisualizationDiagnostics {
                phase: None,
                sampled_events: None,
                skipped_batches: None,
                queue_bytes: None,
                error: None,
            },
            session_generation: 0,
            diagnostic_sequence: 0,
            piezo: Default::default(),
        }
    }

    #[gpui::test]
    async fn mounted_controls_activate_with_tab_enter_space_and_ignore_disabled_actions(
        cx: &mut TestAppContext,
    ) {
        let (view, window_cx) = cx.add_window_view(ActivationHarness::new);
        window_cx.update(|window, app| window.draw(app).clear(app));

        press_and_release_keys(window_cx, "tab enter");
        assert_eq!(view.read_with(window_cx, |view, _| view.action_count), 1);
        press_and_release_keys(window_cx, "tab space");
        assert!(view.read_with(window_cx, |view, _| view.toggle));
        press_and_release_keys(window_cx, "tab enter");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.edit_launch_count),
            1
        );
        press_and_release_keys(window_cx, "tab enter");
        assert_eq!(view.read_with(window_cx, |view, _| view.disabled_count), 0);

        let disabled_bounds = window_cx.debug_bounds("keyboard-disabled").unwrap();
        window_cx.simulate_click(disabled_bounds.center(), gpui::Modifiers::default());
        assert_eq!(view.read_with(window_cx, |view, _| view.disabled_count), 0);
        let action_count_before_pointer = view.read_with(window_cx, |view, _| view.action_count);
        let action_bounds = window_cx.debug_bounds("keyboard-action").unwrap();
        window_cx.simulate_click(action_bounds.center(), gpui::Modifiers::default());
        assert_eq!(
            view.read_with(window_cx, |view, _| view.action_count),
            action_count_before_pointer + 1
        );
    }

    #[gpui::test]
    async fn mounted_camera_editor_keeps_enter_locked_and_escape_cancels_the_draft(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| DeviceControlsWindow::new(supervisor, window, cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.controller
                    .rebase(8, DeviceSensorConfiguration::default(), None);
                view.begin_edit(EditTarget::XMask, window, cx);
            });
        });
        window_cx.update(|window, app| window.draw(app).clear(app));

        press_and_release_keys(window_cx, "5 enter");
        assert_eq!(
            view.read_with(window_cx, |view, _| {
                (
                    view.edit_session.target(),
                    view.controller.configuration().unwrap().x_mask.clone(),
                    view.message.clone(),
                )
            }),
            (
                Some(EditTarget::XMask),
                vec![0; 20],
                "Sensor writes are locked by the active source or live recording state.".into(),
            )
        );

        press_and_release_keys(window_cx, "escape");
        assert_eq!(
            view.read_with(window_cx, |view, _| {
                (
                    view.edit_session.target(),
                    view.controller.configuration().unwrap().x_mask.clone(),
                )
            }),
            (None, vec![0; 20])
        );
    }

    #[gpui::test]
    async fn mounted_raw_threshold_enter_commits_and_matching_return_releases_repeated_queue_submission(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let original = DeviceSensorConfiguration::default();
        let mut state = configuration_state(57, 1, 1, wire::ApplyStatus::AppliedUnverified);
        state.current = Some(original.clone());
        state.current_origin = wire::ValueOrigin::ApplicationShadow;
        state.applied = Some(original.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        state.readback_mode = wire::ReadbackMode::ApplicationShadow;
        let mut snapshot = live_camera_snapshot(state.clone());
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        snapshot.acknowledged_configuration = Some(original.clone());
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        let supervisor = Supervisor::new();
        let receiver = supervisor.install_test_control_channel(snapshot);
        let view_supervisor = supervisor.clone();
        let (view, window_cx) = cx.add_window_view(move |window, cx| {
            DeviceControlsWindow::new(view_supervisor, window, cx)
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.controller
                    .rebase(57, original.clone(), Some(original.clone()));
                view.show_expert_raw_thresholds = true;
                view.begin_edit(EditTarget::Bias(wire::AttributeId::BiasDiffOn), window, cx);
            });
        });
        window_cx.update(|window, app| window.draw(app).clear(app));

        press_and_release_keys(window_cx, "7 7 enter");

        assert_eq!(
            view.read_with(window_cx, |view, _| {
                (
                    view.edit_session.target(),
                    view.controller.configuration().unwrap().biases.diff_on,
                    view.controller.dirty(),
                )
            }),
            (None, 77, true)
        );
        window_cx.update(|_, cx| view.update(cx, |view, cx| view.apply(cx)));
        let crate::process_supervisor::Control::Configuration(
            first_packet,
            first_generation,
            first_request,
        ) = receiver.try_recv().unwrap()
        else {
            panic!("mounted camera controller did not enqueue a configuration request");
        };
        assert_eq!((first_generation, first_request), (57, 2));
        let first =
            configuration::decode_configuration_state(&first_packet, Some(57), Some(1), None)
                .unwrap();
        assert_eq!(first.requested.biases.diff_on, 77);
        assert_eq!(first.apply_status, wire::ApplyStatus::Pending);
        assert_eq!(first.applied, Some(original.clone()));
        assert_eq!(first.applied_origin, wire::ValueOrigin::ApplicationShadow);
        assert_eq!(first.readback_mode, wire::ReadbackMode::ApplicationShadow);

        let mut stale_return = supervisor.snapshot().configuration_state.unwrap();
        stale_return.request_id = 3;
        stale_return.apply_status = wire::ApplyStatus::DriverCallReturned;
        assert!(
            supervisor
                .accept_worker_configuration_state_for_test(stale_return)
                .is_err()
        );
        assert_eq!(
            supervisor.snapshot().pending_configuration_request,
            Some((57, 2))
        );
        assert!(!view.read_with(window_cx, |view, _| {
            view.controller.may_apply_live(&supervisor.snapshot())
        }));

        let mut returned = supervisor.snapshot().configuration_state.unwrap();
        returned.apply_status = wire::ApplyStatus::DriverCallReturned;
        supervisor
            .accept_worker_configuration_state_for_test(returned)
            .unwrap();
        let returned_snapshot = supervisor.snapshot();
        window_cx.update(|_, cx| {
            view.update(cx, |view, _| view.controller.sync(&returned_snapshot));
        });
        assert_eq!(
            returned_snapshot
                .configuration_state
                .as_ref()
                .unwrap()
                .apply_status,
            wire::ApplyStatus::DriverCallReturned
        );
        assert_eq!(
            returned_snapshot
                .configuration_state
                .as_ref()
                .unwrap()
                .applied,
            Some(original.clone())
        );
        assert_eq!(
            returned_snapshot.acknowledged_configuration,
            Some(original.clone())
        );
        assert_eq!(
            view.read_with(window_cx, |view, _| (
                view.controller.pending_request(),
                view.controller.submitted_request(),
                view.controller.applied().cloned(),
            )),
            (
                None,
                Some(ConfigurationRequest::new(57, 2)),
                Some(original.clone())
            )
        );

        window_cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.controller
                    .set_expert_raw_threshold(
                        &returned_snapshot,
                        wire::AttributeId::BiasDiffOff,
                        88,
                    )
                    .unwrap();
                view.apply(cx);
            });
        });
        let crate::process_supervisor::Control::Configuration(
            second_packet,
            second_generation,
            second_request,
        ) = receiver.try_recv().unwrap()
        else {
            panic!("matching driver-call return did not release the next submission");
        };
        assert_eq!((second_generation, second_request), (57, 3));
        let second =
            configuration::decode_configuration_state(&second_packet, Some(57), Some(2), None)
                .unwrap();
        assert_eq!(second.requested.biases.diff_on, 77);
        assert_eq!(second.requested.biases.diff_off, 88);
        assert_eq!(second.applied, Some(original));
        assert_eq!(second.readback_mode, wire::ReadbackMode::ApplicationShadow);
    }

    #[gpui::test]
    async fn mounted_camera_controls_disclosure_activates_with_enter_and_space(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| DeviceControlsWindow::new(supervisor, window, cx));
        window_cx.update(|window, app| window.draw(app).clear(app));

        press_and_release_keys(window_cx, "tab enter");
        assert!(view.read_with(window_cx, |view, _| view.show_advanced_biases));
        press_and_release_keys(window_cx, "space");
        assert!(!view.read_with(window_cx, |view, _| view.show_advanced_biases));
    }

    #[test]
    fn expert_raw_threshold_descriptor_requires_native_evk4_wire_representation_bounds() {
        let capabilities = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
        for (id, expected_path) in [
            (wire::AttributeId::BiasDiffOn, "biases.diff_on"),
            (wire::AttributeId::BiasDiffOff, "biases.diff_off"),
        ] {
            let descriptor = capabilities
                .attributes
                .iter()
                .find(|attribute| attribute.id == id)
                .unwrap();
            assert_eq!(descriptor.field_path, expected_path);
            assert_eq!(descriptor.value_type(), wire::AttributeValueType::Int16);
            assert!(descriptor.writable);
            assert_eq!(descriptor.change_mode, wire::ChangeMode::LiveUpdate);
            assert_eq!(
                descriptor.readback_mode,
                wire::ReadbackMode::ApplicationShadow
            );
            assert_eq!(
                descriptor.bounds.knowledge,
                wire::ConstraintKnowledge::Known
            );
            assert_eq!(
                descriptor.bounds.provenance,
                wire::ConstraintProvenance::WireType
            );
            assert_eq!(descriptor.bounds.minimum, Some(CapabilityValue::Int16(0)));
            assert_eq!(
                descriptor.bounds.maximum,
                Some(CapabilityValue::Int16(i16::from(u8::MAX)))
            );
            assert_eq!(descriptor.bounds.tuple_length, 0);
            assert_eq!(
                descriptor.bounds.minimum_provenance,
                wire::ConstraintProvenance::WireType
            );
            assert_eq!(
                descriptor.bounds.maximum_provenance,
                wire::ConstraintProvenance::WireType
            );
            assert!(raw_threshold_descriptor(&capabilities, id).is_some());

            let mut wrong_bounds = capabilities.clone();
            wrong_bounds
                .attributes
                .iter_mut()
                .find(|attribute| attribute.id == id)
                .unwrap()
                .bounds
                .maximum = Some(CapabilityValue::Int16(254));
            assert!(raw_threshold_descriptor(&wrong_bounds, id).is_none());
        }
        let mut wrong_version = capabilities.clone();
        wrong_version.driver_version = "0.18.2".into();
        assert!(raw_threshold_descriptor(&wrong_version, wire::AttributeId::BiasDiffOn).is_none());
        let mut wrong_model = capabilities;
        wrong_model.model = wire::DeviceModel::PropheseeEvk3Hd;
        assert!(raw_threshold_descriptor(&wrong_model, wire::AttributeId::BiasDiffOff).is_none());
    }

    #[test]
    fn expert_raw_threshold_controller_commits_to_draft_without_claiming_application() {
        let capabilities = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
        let original = DeviceSensorConfiguration::default();
        let mut controller = DeviceControlsController::default();
        controller.rebase(57, original.clone(), Some(original.clone()));
        let mut snapshot = live_camera_snapshot(configuration_state(
            57,
            0,
            0,
            wire::ApplyStatus::NotRequested,
        ));
        snapshot.device_capabilities = Some(capabilities);
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));

        controller
            .set_expert_raw_threshold(&snapshot, wire::AttributeId::BiasDiffOn, 0)
            .unwrap();
        controller
            .set_expert_raw_threshold(&snapshot, wire::AttributeId::BiasDiffOff, 255)
            .unwrap();

        let draft = controller.configuration().unwrap();
        assert_eq!(draft.biases.diff_on, 0);
        assert_eq!(draft.biases.diff_off, i16::from(u8::MAX));
        assert!(controller.dirty());
        assert_eq!(controller.applied().cloned(), Some(original.clone()));
        assert!(controller.pending_request().is_none());
        assert!(controller.submitted_request().is_none());

        let committed = controller.configuration().unwrap().clone();
        assert!(
            controller
                .set_expert_raw_threshold(&snapshot, wire::AttributeId::BiasDiffOn, 256)
                .unwrap_err()
                .contains("0 to 255")
        );
        let mut wrong_profile = snapshot.clone();
        wrong_profile.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.18.2", None).unwrap());
        assert!(
            controller
                .set_expert_raw_threshold(&wrong_profile, wire::AttributeId::BiasDiffOn, 42)
                .unwrap_err()
                .contains("native driver has not published")
        );
        let mut recording = snapshot.clone();
        recording.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Recording,
        )));
        assert!(
            controller
                .set_expert_raw_threshold(&recording, wire::AttributeId::BiasDiffOff, 42)
                .unwrap_err()
                .contains("locked")
        );
        let mut pending = snapshot.clone();
        pending.pending_configuration_request = Some((57, 1));
        assert!(
            controller
                .set_expert_raw_threshold(&pending, wire::AttributeId::BiasDiffOff, 42)
                .unwrap_err()
                .contains("outstanding")
        );
        assert_eq!(controller.configuration(), Some(&committed));
    }

    #[test]
    fn expert_raw_threshold_code_accepts_only_unsigned_byte_values() {
        assert_eq!(parse_raw_threshold_code("0"), Ok(0));
        assert_eq!(parse_raw_threshold_code("255"), Ok(i16::from(u8::MAX)));
        assert!(parse_raw_threshold_code("-1").is_err());
        assert!(parse_raw_threshold_code("256").is_err());
        assert!(parse_raw_threshold_code("1.5").is_err());
    }

    #[test]
    fn raw_bias_editors_fail_closed_without_verified_native_safe_bounds() {
        let caps = capabilities();
        let mut controller = DeviceControlsController::default();
        let original = DeviceSensorConfiguration::default();
        controller.rebase(3, original.clone(), None);
        for (id, _) in BIAS_FIELDS {
            assert!(bias_bounds(&caps, id).is_none());
            let error = controller.set_bias(id, 7, &caps).unwrap_err();
            if id == wire::AttributeId::BiasDiff {
                assert!(error.contains("shared threshold"));
            } else {
                assert!(error.contains("safe bounds"));
            }
            assert_eq!(
                bias_value(controller.configuration().unwrap(), id),
                bias_value(&original, id)
            );
        }
        assert!(
            controller
                .set_bias(wire::AttributeId::BiasPr, 100, &caps)
                .unwrap_err()
                .contains("applicability")
        );
        assert!(
            controller
                .set_bias(wire::AttributeId::BiasDiff, 100, &caps)
                .unwrap_err()
                .contains("shared threshold")
        );
        assert!(
            controller
                .set_bias(wire::AttributeId::BiasFo, -1, &caps)
                .unwrap_err()
                .contains("0–255")
        );
        assert!(
            controller
                .set_bias(wire::AttributeId::BiasFo, 256, &caps)
                .unwrap_err()
                .contains("0–255")
        );
        assert_eq!(format_bias_draft(Some(255)), "255 (raw 0xFF)");
        assert!(format_bias_draft(Some(-1)).contains("not representable"));
        assert_eq!(format_bias_draft(None), "Unavailable");
    }

    #[test]
    fn mask_editing_enforces_canonical_lengths_and_unsigned_words() {
        assert_eq!(
            parse_mask_words(&vec!["0"; 20].join(","), 20)
                .unwrap()
                .len(),
            20
        );
        assert!(parse_mask_words("0, 1", 20).is_err());
        assert!(parse_mask_words(&vec!["0"; 20].join(","), 12).is_err());
        assert!(parse_mask_words(&vec!["-1"; 20].join(","), 20).is_err());
        assert!(parse_mask_words(&vec![u64::MAX.to_string(); 21].join(","), 21).is_ok());
        let mut controller = DeviceControlsController::default();
        controller.rebase(2, DeviceSensorConfiguration::default(), None);
        let valid = vec!["3"; 20].join(",");
        assert!(controller.set_mask(EditTarget::XMask, &valid).is_ok());
        assert_eq!(controller.configuration().unwrap().x_mask, vec![3; 20]);
        assert!(controller.set_mask(EditTarget::XMask, "0, 1").is_err());
    }

    #[test]
    fn optional_rate_limiter_descriptor_default_and_reset_are_none() {
        let caps = capabilities();
        let defaults = default_configuration_from_descriptors(&caps);
        assert_eq!(defaults.rate_limiter, None);
        let mut controller = DeviceControlsController::default();
        controller.rebase(1, defaults, None);
        controller
            .update(|configuration| {
                configuration.rate_limiter = Some(RateLimiter {
                    reference_period_us: 200,
                    maximum_events_per_period: u32::MAX,
                })
            })
            .unwrap();
        controller
            .update(|configuration| configuration.rate_limiter = None)
            .unwrap();
        assert_eq!(controller.configuration().unwrap().rate_limiter, None);
        assert!(
            controller
                .update(
                    |configuration| configuration.rate_limiter = Some(RateLimiter {
                        reference_period_us: 0,
                        maximum_events_per_period: 1
                    })
                )
                .is_err()
        );
    }

    #[test]
    fn descriptor_absence_is_checked_before_optional_default_value() {
        let caps = capabilities();
        let descriptor = caps
            .attributes
            .iter()
            .find(|item| item.id == wire::AttributeId::RateLimiter)
            .unwrap();
        assert!(descriptor.default_is_absent);
        assert!(descriptor.default_value.is_none());
        assert!(
            format_descriptor_default(descriptor)
                .starts_with("None (descriptor says default is absent)")
        );
        assert_eq!(
            default_configuration_from_descriptors(&caps).rate_limiter,
            None
        );
    }

    #[test]
    fn live_source_phase_and_recording_diagnostics_gate_sensor_writes() {
        assert!(source_write_policy(
            Some(Source::Camera),
            &Phase::Running,
            true,
            Some(wire::RecordingPhase::Idle)
        ));
        assert!(!source_write_policy(
            Some(Source::Synthetic),
            &Phase::Running,
            true,
            None
        ));
        assert!(!source_write_policy(
            Some(Source::Replay),
            &Phase::Running,
            true,
            None
        ));
        for phase in [
            Phase::Starting,
            Phase::Stopping,
            Phase::Completed,
            Phase::Error,
            Phase::Idle,
        ] {
            assert!(!source_write_policy(
                Some(Source::Camera),
                &phase,
                true,
                Some(wire::RecordingPhase::Idle)
            ));
        }
        for phase in [
            wire::RecordingPhase::Starting,
            wire::RecordingPhase::Recording,
            wire::RecordingPhase::Flushing,
            wire::RecordingPhase::Failed,
        ] {
            assert!(!source_write_policy(
                Some(Source::Camera),
                &Phase::Running,
                true,
                Some(phase)
            ));
        }
    }

    #[test]
    fn unknown_live_recording_phase_blocks_controller_edits_apply_and_default_staging() {
        let mut state = configuration_state(4, 1, 0, wire::ApplyStatus::Pending);
        state.recording.phase = wire::RecordingPhase::Idle;
        let mut snapshot = live_camera_snapshot(state.clone());
        snapshot.device_capabilities = Some(capabilities());
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(None));
        snapshot.acknowledged_configuration = Some(state.requested.clone());
        let mut controller = DeviceControlsController::default();
        controller.rebase(
            state.session_generation,
            state.requested.clone(),
            Some(state.requested.clone()),
        );
        let original = controller.configuration().unwrap().clone();

        assert_eq!(snapshot.diagnostics.as_ref().unwrap().recording.phase, None);
        assert_eq!(
            snapshot
                .configuration_state
                .as_ref()
                .map(|state| state.recording.phase),
            Some(wire::RecordingPhase::Idle)
        );
        assert!(!writes_allowed(&snapshot));
        assert!(
            controller
                .update_when_writable(&snapshot, |configuration| {
                    configuration.enable_output = !configuration.enable_output
                })
                .unwrap_err()
                .contains("locked")
        );
        assert!(
            controller
                .apply(&Supervisor::new(), &snapshot)
                .unwrap_err()
                .contains("unavailable")
        );
        assert!(
            controller
                .stage_driver_defaults(&snapshot)
                .unwrap_err()
                .contains("confirmed idle")
        );
        assert_eq!(controller.configuration(), Some(&original));
        assert!(!controller.dirty());
        assert_eq!(controller.pending_request(), None);
    }

    #[test]
    fn missing_live_recording_diagnostics_block_controller_edits_apply_and_default_staging() {
        let mut state = configuration_state(5, 1, 0, wire::ApplyStatus::NotRequested);
        state.recording.phase = wire::RecordingPhase::Idle;
        let mut snapshot = live_camera_snapshot(state.clone());
        snapshot.device_capabilities = Some(capabilities());
        let acknowledged = state.requested.clone();
        snapshot.acknowledged_configuration = Some(acknowledged.clone());
        let mut controller = DeviceControlsController::default();
        controller.rebase(
            state.session_generation,
            state.requested,
            Some(acknowledged),
        );
        let original = controller.configuration().unwrap().clone();

        assert_eq!(snapshot.diagnostics, None);
        assert_eq!(
            snapshot
                .configuration_state
                .as_ref()
                .map(|state| state.recording.phase),
            Some(wire::RecordingPhase::Idle)
        );
        assert!(!writes_allowed(&snapshot));
        assert!(
            controller
                .update_when_writable(&snapshot, |configuration| {
                    configuration.enable_output = !configuration.enable_output
                })
                .unwrap_err()
                .contains("locked")
        );
        assert_eq!(controller.configuration(), Some(&original));
        assert!(!controller.dirty());
        assert!(
            controller
                .apply(&Supervisor::new(), &snapshot)
                .unwrap_err()
                .contains("unavailable")
        );
        assert!(
            controller
                .stage_driver_defaults(&snapshot)
                .unwrap_err()
                .contains("confirmed idle")
        );
        assert_eq!(controller.configuration(), Some(&original));
        assert!(!controller.dirty());
        assert_eq!(controller.pending_request(), None);
    }

    #[test]
    fn grouped_controls_keep_open_time_sensor_fields_read_only_and_display_host_scoped() {
        let caps = capabilities();
        for id in [
            wire::AttributeId::Clock,
            wire::AttributeId::EnableExternalTrigger,
            wire::AttributeId::RateLimiter,
        ] {
            let descriptor = caps
                .attributes
                .iter()
                .find(|attribute| attribute.id == id)
                .unwrap();
            assert!(requires_reopen(id));
            assert_eq!(descriptor.change_mode, wire::ChangeMode::ReopenRequired);
            assert!(!descriptor_live_writable(descriptor));
            assert!(
                descriptor_control_status(Some(descriptor), true).contains("Requires reopening")
            );
        }
        for id in [
            wire::AttributeId::XMask,
            wire::AttributeId::YMask,
            wire::AttributeId::PixelMask,
        ] {
            let descriptor = caps
                .attributes
                .iter()
                .find(|attribute| attribute.id == id)
                .unwrap();
            assert!(descriptor_live_writable(descriptor));
            assert!(descriptor_control_status(Some(descriptor), true).contains("draft"));
            assert!(descriptor_control_status(Some(descriptor), false).contains("Locked"));
        }
        let diff = caps
            .attributes
            .iter()
            .find(|attribute| attribute.id == wire::AttributeId::BiasDiffOn)
            .unwrap();
        assert!(
            bias_control_status(wire::AttributeId::BiasDiffOn, Some(diff), None, true)
                .contains("safe bounds unknown")
        );
        assert!(
            bias_control_status(wire::AttributeId::BiasDiff, None, None, true)
                .contains("Shared threshold reference")
        );

        let mut state = configuration_state(14, 1, 0, wire::ApplyStatus::NotRequested);
        state.recording.phase = wire::RecordingPhase::Idle;
        let mut snapshot = live_camera_snapshot(state);
        snapshot.source = Some(Source::Synthetic);
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        let mut sensor = DeviceControlsController::default();
        sensor.rebase(14, DeviceSensorConfiguration::default(), None);
        assert!(!writes_allowed(&snapshot));
        assert!(
            sensor
                .update_when_writable(&snapshot, |configuration| {
                    configuration.enable_output = false
                })
                .unwrap_err()
                .contains("locked")
        );
        let mut display = DisplayControlsController::default();
        display.sync(&snapshot);
        display.stage(|settings| settings.display_mode = wire::DisplayMode::Automatic);
        assert!(display.dirty());
        assert_eq!(
            display
                .configuration()
                .map(|settings| settings.display_mode),
            Some(wire::DisplayMode::Automatic)
        );
    }

    #[test]
    fn controller_separates_live_apply_from_open_time_reconnect_queue_requests() {
        let original = DeviceSensorConfiguration::default();
        let mut state = configuration_state(71, 1, 1, wire::ApplyStatus::AppliedUnverified);
        state.current = Some(original.clone());
        state.current_origin = wire::ValueOrigin::ApplicationShadow;
        state.applied = Some(original.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        state.readback_mode = wire::ReadbackMode::ApplicationShadow;
        let mut snapshot = live_camera_snapshot(state.clone());
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        snapshot.acknowledged_configuration = Some(original.clone());
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        let supervisor = Supervisor::new();
        let receiver = supervisor.install_test_control_channel(snapshot.clone());
        let mut controller = DeviceControlsController::default();
        controller.rebase(71, original.clone(), Some(original.clone()));
        controller
            .update(|configuration| {
                configuration.enable_output = false;
                configuration.clock = wire::ClockValue::External;
                configuration.enable_external_trigger = false;
                configuration.rate_limiter = Some(RateLimiter {
                    reference_period_us: 31,
                    maximum_events_per_period: 4_000_000,
                });
            })
            .unwrap();
        assert!(controller.may_apply_live(&snapshot));
        assert!(!controller.may_apply_reopen(&snapshot));

        controller.apply(&supervisor, &snapshot).unwrap();
        let crate::process_supervisor::Control::Configuration(
            live_packet,
            live_generation,
            live_request,
        ) = receiver.try_recv().unwrap()
        else {
            panic!("live sensor request was not sent through the supervisor queue");
        };
        assert_eq!((live_generation, live_request), (71, 2));
        let live = configuration::decode_configuration_state(&live_packet, Some(71), Some(1), None)
            .unwrap();
        assert!(!live.requested.enable_output);
        assert_eq!(live.requested.clock, wire::ClockValue::Internal);
        assert!(live.requested.enable_external_trigger);
        assert_eq!(live.requested.rate_limiter, None);

        let mut returned = supervisor.snapshot().configuration_state.unwrap();
        returned.apply_status = wire::ApplyStatus::DriverCallReturned;
        supervisor
            .accept_worker_configuration_state_for_test(returned)
            .unwrap();
        snapshot = supervisor.snapshot();
        controller.sync(&snapshot);
        assert_eq!(controller.applied().cloned(), Some(original.clone()));
        assert!(controller.dirty());
        assert!(controller.may_apply_reopen(&snapshot));

        controller.apply_reopen(&supervisor, &snapshot).unwrap();
        let crate::process_supervisor::Control::Configuration(
            reopen_packet,
            reopen_generation,
            reopen_request,
        ) = receiver.try_recv().unwrap()
        else {
            panic!("open-time settings did not use the camera-reopen queue route");
        };
        assert_eq!((reopen_generation, reopen_request), (71, 3));
        let reopened = configuration::decode_camera_reconnect_request(&reopen_packet).unwrap();
        assert!(!reopened.requested.enable_output);
        assert_eq!(reopened.requested.clock, wire::ClockValue::External);
        assert!(!reopened.requested.enable_external_trigger);
        assert_eq!(
            reopened.requested.rate_limiter,
            Some(RateLimiter {
                reference_period_us: 31,
                maximum_events_per_period: 4_000_000,
            })
        );
        assert_eq!(
            reopened.applied,
            Some(DeviceSensorConfiguration {
                enable_output: true,
                ..original
            })
        );
        assert_eq!(
            reopened.readback_mode,
            wire::ReadbackMode::ApplicationShadow
        );
    }

    #[test]
    fn reconnect_reestablishes_unchanged_live_requested_settings_with_typed_intent() {
        let original = DeviceSensorConfiguration::default();
        let mut state = configuration_state(71, 1, 1, wire::ApplyStatus::AppliedUnverified);
        state.current = Some(original.clone());
        state.current_origin = wire::ValueOrigin::ApplicationShadow;
        state.applied = Some(original.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        let mut snapshot = camera_request_snapshot(state, original.clone(), None);
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        let supervisor = Supervisor::new();
        let receiver = supervisor.install_test_control_channel(snapshot.clone());
        let mut controller = DeviceControlsController::default();
        controller.sync(&snapshot);
        assert!(controller.may_apply_reopen(&snapshot));
        controller
            .update(|value| value.enable_output = false)
            .unwrap();
        assert!(!controller.may_apply_reopen(&snapshot));
        controller.apply(&supervisor, &snapshot).unwrap();
        assert!(receiver.try_recv().is_ok());
        let mut returned = supervisor.snapshot().configuration_state.unwrap();
        returned.apply_status = wire::ApplyStatus::DriverCallReturned;
        supervisor
            .accept_worker_configuration_state_for_test(returned.clone())
            .unwrap();
        snapshot = supervisor.snapshot();
        controller.sync(&snapshot);
        assert!(!snapshot.pending_camera_reopen);
        assert!(controller.may_apply_reopen(&snapshot));
        controller.apply_reopen(&supervisor, &snapshot).unwrap();
        let crate::process_supervisor::Control::Configuration(packet, generation, request_id) =
            receiver.try_recv().unwrap()
        else {
            panic!("explicit reconnect was not queued");
        };
        assert_eq!((generation, request_id), (71, 3));
        let requested = configuration::decode_camera_reconnect_request(&packet).unwrap();
        assert_eq!(requested.requested, returned.requested);
        assert_eq!(requested.requested.clock, original.clock);
        assert_eq!(
            requested.requested.enable_external_trigger,
            original.enable_external_trigger
        );
        assert_eq!(requested.requested.rate_limiter, original.rate_limiter);
        assert_eq!(requested.applied, Some(original));
        assert!(supervisor.snapshot().pending_camera_reopen);
        assert!(configuration::decode_configuration_state(&packet, None, None, None).is_err());
        let mut fresh = requested;
        fresh.session_generation = 72;
        fresh.request_id = 1;
        fresh.acknowledged_request_id = 1;
        fresh.recording.session_generation = 72;
        fresh.current = Some(fresh.requested.clone());
        fresh.applied = Some(fresh.requested.clone());
        fresh.apply_status = wire::ApplyStatus::AppliedUnverified;
        fresh.readback_mode = wire::ReadbackMode::Unavailable;
        supervisor
            .accept_worker_configuration_state_for_test(fresh.clone())
            .unwrap();
        let snapshot = supervisor.snapshot();
        controller.sync(&snapshot);
        assert!(!snapshot.pending_camera_reopen);
        assert_eq!(controller.configuration(), Some(&fresh.requested));
        assert_eq!(controller.applied().cloned(), Some(fresh.requested));
        assert_eq!(
            snapshot.configuration_state.unwrap().readback_mode,
            wire::ReadbackMode::Unavailable
        );
    }

    #[test]
    fn driver_call_return_finishes_submission_without_promoting_it_to_applied_state() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut requested = acknowledged.clone();
        requested.enable_output = false;
        let mut controller = DeviceControlsController::default();
        controller.rebase(21, acknowledged.clone(), Some(acknowledged.clone()));
        controller.set_draft_for_test(requested.clone());
        controller.stage_pending_for_test(ConfigurationRequest::new(21, 2), requested.clone());

        let mut returned = configuration_state(21, 2, 1, wire::ApplyStatus::DriverCallReturned);
        returned.requested = requested.clone();
        returned.current = Some(acknowledged.clone());
        returned.current_origin = wire::ValueOrigin::ApplicationShadow;
        returned.applied = Some(acknowledged.clone());
        returned.applied_origin = wire::ValueOrigin::ApplicationShadow;
        returned.readback_mode = wire::ReadbackMode::ApplicationShadow;
        let mut snapshot = camera_request_snapshot(returned.clone(), acknowledged.clone(), None);

        controller.sync(&snapshot);

        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.pending_for_ui(&snapshot), None);
        assert_eq!(
            controller.submitted_request(),
            Some(ConfigurationRequest::new(21, 2))
        );
        assert_eq!(controller.session.expected(), Some(&requested));
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(!controller.dirty());
        assert!(controller.may_submit_after_result(&snapshot));
        let mut pending_status = snapshot.clone();
        pending_status
            .configuration_state
            .as_mut()
            .unwrap()
            .apply_status = wire::ApplyStatus::Pending;
        assert!(!controller.may_submit_after_result(&pending_status));
        let mut stale_result = snapshot.clone();
        stale_result.configuration_state = Some(configuration_state(
            20,
            2,
            1,
            wire::ApplyStatus::DriverCallReturned,
        ));
        assert!(!controller.may_submit_after_result(&stale_result));
        assert_eq!(
            snapshot.configuration_state.as_ref().unwrap().applied,
            Some(acknowledged.clone())
        );
        assert_eq!(
            snapshot.acknowledged_configuration,
            Some(acknowledged.clone())
        );

        let matching_snapshot = snapshot.clone();
        snapshot.pending_configuration_request = Some((21, 2));
        controller.sync(&snapshot);
        assert_eq!(controller.pending_request(), None);
        assert_eq!(
            controller.pending_for_ui(&snapshot),
            Some(ConfigurationRequest::new(21, 2))
        );
        assert_eq!(
            controller.submitted_request(),
            Some(ConfigurationRequest::new(21, 2))
        );
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        let mut newer_pending_snapshot = snapshot.clone();
        newer_pending_snapshot.pending_configuration_request = Some((21, 3));
        assert_eq!(
            controller.pending_for_ui(&newer_pending_snapshot),
            Some(ConfigurationRequest::new(21, 3))
        );

        let mut edited_while_submitted = controller.clone();
        edited_while_submitted
            .update_when_writable(&matching_snapshot, |configuration| {
                configuration.mask_intersection_only = true;
            })
            .unwrap();
        assert!(edited_while_submitted.dirty());
        let admission_error = edited_while_submitted
            .apply(&Supervisor::new(), &matching_snapshot)
            .unwrap_err();
        assert!(
            admission_error.contains("physical camera controls require a ready, active camera")
        );
        let stale_error = edited_while_submitted
            .apply(&Supervisor::new(), &stale_result)
            .unwrap_err();
        assert!(stale_error.contains("matching camera driver-call return is required"));
        let pending_status_error = edited_while_submitted
            .apply(&Supervisor::new(), &pending_status)
            .unwrap_err();
        assert!(pending_status_error.contains("matching camera driver-call return is required"));
        assert_eq!(edited_while_submitted.pending_request(), None);
        assert_eq!(
            edited_while_submitted.submitted_request(),
            Some(ConfigurationRequest::new(21, 2))
        );
        let pending_error = edited_while_submitted
            .apply(&Supervisor::new(), &snapshot)
            .unwrap_err();
        assert!(pending_error.contains("Waiting for the outstanding configuration submission"));
        assert_eq!(edited_while_submitted.pending_request(), None);
        assert_eq!(
            edited_while_submitted.applied().cloned(),
            Some(acknowledged.clone())
        );

        let mut recording_snapshot = matching_snapshot.clone();
        recording_snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Recording,
        )));
        let recording_error = edited_while_submitted
            .apply(&Supervisor::new(), &recording_snapshot)
            .unwrap_err();
        assert!(recording_error.contains("recording is locked"));
        assert_eq!(edited_while_submitted.pending_request(), None);
        assert_eq!(
            edited_while_submitted.submitted_request(),
            Some(ConfigurationRequest::new(21, 2))
        );
        assert_eq!(
            edited_while_submitted.applied().cloned(),
            Some(acknowledged.clone())
        );

        let mut unknown_recording = matching_snapshot.clone();
        unknown_recording.diagnostics = None;
        assert!(
            edited_while_submitted
                .apply(&Supervisor::new(), &unknown_recording)
                .unwrap_err()
                .contains("recording is locked")
        );
        let mut disconnected = matching_snapshot.clone();
        disconnected.phase = Phase::Error;
        assert!(
            edited_while_submitted
                .apply(&Supervisor::new(), &disconnected)
                .unwrap_err()
                .contains("recording is locked")
        );

        let mut applied = returned;
        applied.apply_status = wire::ApplyStatus::AppliedUnverified;
        applied.acknowledged_request_id = applied.request_id;
        applied.applied = Some(requested.clone());
        applied.applied_origin = wire::ValueOrigin::ApplicationShadow;
        let applied_snapshot = camera_request_snapshot(applied, requested.clone(), None);
        controller.sync(&applied_snapshot);
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.applied().cloned(), Some(requested.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(!controller.dirty());
        edited_while_submitted.sync(&applied_snapshot);
        assert_eq!(edited_while_submitted.submitted_request(), None);
        assert_eq!(edited_while_submitted.applied().cloned(), Some(requested));
        assert!(edited_while_submitted.dirty());
        assert_ne!(
            edited_while_submitted.configuration(),
            edited_while_submitted.applied()
        );
    }

    fn live_sensor_then_display_ack(observe_pending: bool) {
        let original = DeviceSensorConfiguration::default();
        let mut initial = configuration_state(71, 1, 1, wire::ApplyStatus::AppliedUnverified);
        initial.current = Some(original.clone());
        initial.current_origin = wire::ValueOrigin::ApplicationShadow;
        initial.applied = Some(original.clone());
        initial.applied_origin = wire::ValueOrigin::ApplicationShadow;
        let mut snapshot = camera_request_snapshot(initial, original.clone(), None);
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        let supervisor = Supervisor::new();
        let receiver = supervisor.install_test_control_channel(snapshot.clone());
        let mut sensor = DeviceControlsController::default();
        let mut display = DisplayControlsController::default();
        sensor.sync(&snapshot);
        display.sync(&snapshot);
        sensor.update(|value| value.enable_output = false).unwrap();
        sensor.apply(&supervisor, &snapshot).unwrap();
        assert!(receiver.try_recv().is_ok());
        let mut returned = supervisor.snapshot().configuration_state.unwrap();
        returned.apply_status = wire::ApplyStatus::DriverCallReturned;
        supervisor
            .accept_worker_configuration_state_for_test(returned.clone())
            .unwrap();
        snapshot = supervisor.snapshot();
        sensor.sync(&snapshot);
        display.sync(&snapshot);
        let requested_sensor = snapshot
            .configuration_state
            .as_ref()
            .unwrap()
            .requested
            .clone();
        assert_eq!(sensor.configuration(), Some(&requested_sensor));
        assert!(sensor.may_submit_after_result(&snapshot));
        display.stage(|settings| settings.target_fps = 20);
        display.apply(&supervisor, &snapshot).unwrap();
        assert!(receiver.try_recv().is_ok());
        snapshot = supervisor.snapshot();
        if observe_pending {
            sensor.sync(&snapshot);
        }
        let mut completed = snapshot.configuration_state.clone().unwrap();
        completed.apply_status = wire::ApplyStatus::AppliedUnverified;
        completed.acknowledged_request_id = completed.request_id;
        let packet = configuration::encode_configuration_state(&completed).unwrap();
        let completed =
            configuration::decode_configuration_state(&packet, Some(71), Some(2), None).unwrap();
        supervisor
            .accept_worker_configuration_state_for_test(completed)
            .unwrap();
        snapshot = supervisor.snapshot();
        sensor.sync(&snapshot);
        display.sync(&snapshot);
        assert_eq!(display.applied().unwrap().target_fps, 20);
        assert_eq!(
            snapshot.acknowledged_configuration.as_ref(),
            Some(&original)
        );
        assert_eq!(
            snapshot.configuration_state.as_ref().unwrap().requested,
            requested_sensor
        );
        assert_eq!(
            snapshot.configuration_state.as_ref().unwrap().readback_mode,
            wire::ReadbackMode::Unavailable
        );
        assert_eq!(sensor.applied().cloned(), Some(original.clone()));
        assert_eq!(sensor.configuration(), Some(&requested_sensor));
        assert_eq!(
            sensor.submitted_request(),
            Some(ConfigurationRequest::new(71, 3))
        );
        assert!(sensor.may_submit_after_result(&snapshot));

        let mut stale = snapshot.clone();
        stale.configuration_state = Some(returned);
        sensor.sync(&stale);
        assert_eq!(
            sensor.submitted_request(),
            Some(ConfigurationRequest::new(71, 3))
        );
        assert_eq!(sensor.configuration(), Some(&requested_sensor));

        sensor
            .update(|value| value.mask_intersection_only = true)
            .unwrap();
        assert!(sensor.may_apply_live(&snapshot));
        sensor.apply(&supervisor, &snapshot).unwrap();
        let crate::process_supervisor::Control::Configuration(packet, generation, request_id) =
            receiver.try_recv().unwrap()
        else {
            panic!("subsequent sensor request was not queued");
        };
        assert_eq!((generation, request_id), (71, 4));
        let request =
            configuration::decode_configuration_state(&packet, Some(71), Some(3), None).unwrap();
        assert!(!request.requested.enable_output);
        assert!(request.requested.mask_intersection_only);
        assert_eq!(request.applied, Some(original));
    }

    #[test]
    fn display_ack_preserves_live_sensor_draft_with_pending_observed() {
        live_sensor_then_display_ack(true);
    }

    #[test]
    fn display_ack_preserves_live_sensor_draft_with_pending_coalesced() {
        live_sensor_then_display_ack(false);
    }

    #[test]
    fn display_controller_accepts_newer_terminal_state_without_pending_snapshot() {
        let original = configuration::VisualizationSettings::default();
        let requested = configuration::VisualizationSettings {
            target_fps: 20,
            ..original.clone()
        };
        let mut controller = DisplayControlsController::default();
        controller.rebase(41, requested.clone(), Some(original));
        controller.stage_submitted_for_test(ConfigurationRequest::new(41, 2), requested.clone());
        let mut state = configuration_state(41, 3, 3, wire::ApplyStatus::AppliedUnverified);
        state.visualization = requested.clone();
        let snapshot = live_camera_snapshot(state);
        controller.sync(&snapshot);
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.configuration(), Some(&requested));
        assert_eq!(controller.applied().cloned(), Some(requested.clone()));
        assert!(controller.may_submit_after_result(&snapshot));
    }

    #[test]
    fn display_driver_return_is_submitted_not_applied_until_terminal_state_arrives() {
        let acknowledged = configuration::VisualizationSettings::default();
        let mut requested = acknowledged.clone();
        requested.display_mode = wire::DisplayMode::Automatic;
        let mut controller = DisplayControlsController::default();
        controller.rebase(41, requested.clone(), Some(acknowledged.clone()));
        controller.stage_pending_for_test(ConfigurationRequest::new(41, 7), requested.clone());
        let mut returned = configuration_state(41, 7, 1, wire::ApplyStatus::DriverCallReturned);
        returned.visualization = requested.clone();
        let mut snapshot = Snapshot {
            phase: Phase::Running,
            source: Some(Source::Replay),
            configuration_state: Some(returned.clone()),
            ..Snapshot::default()
        };

        controller.sync(&snapshot);

        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.pending_for_ui(&snapshot), None);
        assert_eq!(
            controller.submitted_request(),
            Some(ConfigurationRequest::new(41, 7))
        );
        assert_eq!(controller.session.expected(), Some(&requested));
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(!controller.dirty());
        assert!(controller.may_submit_after_result(&snapshot));
        let mut pending_status = snapshot.clone();
        pending_status
            .configuration_state
            .as_mut()
            .unwrap()
            .apply_status = wire::ApplyStatus::Pending;
        assert!(!controller.may_submit_after_result(&pending_status));
        let mut stale_result = snapshot.clone();
        stale_result.configuration_state = Some(configuration_state(
            40,
            7,
            1,
            wire::ApplyStatus::DriverCallReturned,
        ));
        assert!(!controller.may_submit_after_result(&stale_result));

        let matching_snapshot = snapshot.clone();
        snapshot.pending_configuration_request = Some((41, 7));
        controller.sync(&snapshot);
        assert_eq!(controller.pending_request(), None);
        assert_eq!(
            controller.pending_for_ui(&snapshot),
            Some(ConfigurationRequest::new(41, 7))
        );
        assert_eq!(
            controller.submitted_request(),
            Some(ConfigurationRequest::new(41, 7))
        );
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&requested));

        let mut edited_while_submitted = controller.clone();
        edited_while_submitted.stage(|settings| {
            settings.display_mode = wire::DisplayMode::Manual;
        });
        assert!(edited_while_submitted.dirty());
        let admission_error = edited_while_submitted
            .apply(&Supervisor::new(), &matching_snapshot)
            .unwrap_err();
        assert!(
            admission_error.contains("physical camera controls require a ready, active camera")
        );
        assert!(
            edited_while_submitted
                .apply(&Supervisor::new(), &stale_result)
                .unwrap_err()
                .contains("matching display driver-call return is required")
        );
        assert!(
            edited_while_submitted
                .apply(&Supervisor::new(), &pending_status)
                .unwrap_err()
                .contains("matching display driver-call return is required")
        );
        assert_eq!(edited_while_submitted.pending_request(), None);
        assert_eq!(
            edited_while_submitted.submitted_request(),
            Some(ConfigurationRequest::new(41, 7))
        );
        let pending_error = edited_while_submitted
            .apply(&Supervisor::new(), &snapshot)
            .unwrap_err();
        assert!(pending_error.contains("Wait for the outstanding display submission status"));
        assert_eq!(
            edited_while_submitted.applied().cloned(),
            Some(acknowledged.clone())
        );

        let mut reverted_while_submitted = controller.clone();
        reverted_while_submitted.revert().unwrap();
        assert_eq!(
            reverted_while_submitted.configuration(),
            Some(&acknowledged)
        );
        assert!(reverted_while_submitted.dirty());

        returned.apply_status = wire::ApplyStatus::AppliedUnverified;
        returned.acknowledged_request_id = returned.request_id;
        snapshot.configuration_state = Some(returned);
        snapshot.pending_configuration_request = None;
        controller.sync(&snapshot);
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.applied().cloned(), Some(requested.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(!controller.dirty());

        for mut edited in [edited_while_submitted, reverted_while_submitted] {
            edited.sync(&snapshot);
            assert_eq!(edited.pending_request(), None);
            assert_eq!(edited.submitted_request(), None);
            assert_eq!(edited.applied().cloned(), Some(requested.clone()));
            assert_eq!(
                edited.configuration().unwrap().display_mode,
                wire::DisplayMode::Manual
            );
            assert!(edited.dirty());
        }
    }

    #[test]
    fn display_supersession_and_disconnect_preserve_requested_and_acknowledged_state() {
        let acknowledged = configuration::VisualizationSettings::default();
        let mut submitted = acknowledged.clone();
        submitted.display_mode = wire::DisplayMode::Automatic;
        let mut controller = DisplayControlsController::default();
        controller.rebase(42, submitted.clone(), Some(acknowledged.clone()));
        controller.stage_submitted_for_test(ConfigurationRequest::new(42, 6), submitted.clone());
        let mut newer = configuration_state(42, 7, 6, wire::ApplyStatus::Pending);
        newer.visualization = acknowledged.clone();
        let mut snapshot = Snapshot {
            phase: Phase::Running,
            source: Some(Source::Replay),
            configuration_state: Some(newer),
            pending_configuration_request: Some((42, 7)),
            ..Snapshot::default()
        };

        controller.sync(&snapshot);

        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(42, 7))
        );
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(
            controller.pending_for_ui(&snapshot),
            Some(ConfigurationRequest::new(42, 7))
        );
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert!(
            controller
                .error()
                .unwrap()
                .contains("newer display request replaced")
        );

        let mut stale_return = configuration_state(42, 6, 6, wire::ApplyStatus::DriverCallReturned);
        stale_return.visualization = submitted;
        snapshot.configuration_state = Some(stale_return);
        controller.sync(&snapshot);
        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(42, 7))
        );
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&acknowledged));

        let disconnected = Snapshot {
            phase: Phase::Error,
            source: Some(Source::Replay),
            configuration_error: Some("replay closed".into()),
            ..Snapshot::default()
        };
        controller.sync(&disconnected);
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert_eq!(controller.applied().cloned(), Some(acknowledged));
        assert!(!controller.dirty());
        assert_eq!(controller.error(), Some("replay closed"));
    }

    #[test]
    fn driver_return_followed_by_rejection_retains_acknowledged_values_and_failed_draft() {
        for status in [wire::ApplyStatus::Failed, wire::ApplyStatus::Rejected] {
            let acknowledged = DeviceSensorConfiguration::default();
            let mut requested = acknowledged.clone();
            requested.enable_output = false;
            let mut controller = DeviceControlsController::default();
            controller.rebase(22, acknowledged.clone(), Some(acknowledged.clone()));
            controller.set_draft_for_test(requested.clone());
            controller.stage_pending_for_test(ConfigurationRequest::new(22, 2), requested.clone());

            let mut returned = configuration_state(22, 2, 1, wire::ApplyStatus::DriverCallReturned);
            returned.requested = requested.clone();
            let returned_snapshot = camera_request_snapshot(returned, acknowledged.clone(), None);
            controller.sync(&returned_snapshot);
            assert_eq!(controller.pending_request(), None);
            assert_eq!(
                controller.submitted_request(),
                Some(ConfigurationRequest::new(22, 2))
            );
            assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));

            let mut terminal = configuration_state(22, 2, 1, status);
            terminal.requested = requested.clone();
            terminal.error = Some(format!("{status:?} after driver return"));
            let error = terminal.error.clone();
            let mut terminal_snapshot =
                camera_request_snapshot(terminal, acknowledged.clone(), None);
            terminal_snapshot.configuration_error = error.clone();
            controller.sync(&terminal_snapshot);

            assert_eq!(controller.pending_request(), None);
            assert_eq!(controller.submitted_request(), None);
            assert_eq!(controller.applied().cloned(), Some(acknowledged));
            assert_eq!(controller.configuration(), Some(&requested));
            assert!(controller.dirty());
            assert_eq!(controller.error().map(str::to_owned), error);
        }
    }

    #[test]
    fn stale_and_superseded_returns_never_clear_a_newer_busy_request() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut first_request = acknowledged.clone();
        first_request.enable_output = false;
        let mut second_request = acknowledged.clone();
        second_request.mask_intersection_only = true;
        let mut controller = DeviceControlsController::default();
        controller.rebase(32, acknowledged.clone(), Some(acknowledged.clone()));
        controller.set_draft_for_test(first_request.clone());
        controller.stage_pending_for_test(ConfigurationRequest::new(32, 4), first_request.clone());

        let mut stale_return = configuration_state(32, 3, 3, wire::ApplyStatus::DriverCallReturned);
        stale_return.requested = first_request.clone();
        let stale_snapshot =
            camera_request_snapshot(stale_return, acknowledged.clone(), Some((32, 4)));
        controller.sync(&stale_snapshot);
        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(32, 4))
        );
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&first_request));

        let mut newer_state = configuration_state(32, 5, 0, wire::ApplyStatus::Pending);
        newer_state.requested = second_request.clone();
        let newer_snapshot =
            camera_request_snapshot(newer_state, acknowledged.clone(), Some((32, 5)));
        controller.sync(&newer_snapshot);
        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(32, 5))
        );
        assert_eq!(controller.configuration(), Some(&second_request));
        assert!(
            controller
                .error()
                .unwrap()
                .contains("newer configuration request replaced")
        );

        let mut superseded_return =
            configuration_state(32, 4, 4, wire::ApplyStatus::DriverCallReturned);
        superseded_return.requested = first_request;
        let superseded_snapshot =
            camera_request_snapshot(superseded_return, acknowledged.clone(), Some((32, 5)));
        controller.sync(&superseded_snapshot);
        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(32, 5))
        );
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.applied().cloned(), Some(acknowledged));
        assert_eq!(controller.configuration(), Some(&second_request));
    }

    #[test]
    fn disconnect_clears_unconfirmed_busy_state_and_retains_the_applied_baseline() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut requested = acknowledged.clone();
        requested.enable_output = false;
        let mut controller = DeviceControlsController::default();
        controller.rebase(33, acknowledged.clone(), Some(acknowledged.clone()));
        controller.set_draft_for_test(requested.clone());
        controller.stage_pending_for_test(ConfigurationRequest::new(33, 2), requested.clone());
        let snapshot = Snapshot {
            phase: Phase::Error,
            source: Some(Source::Camera),
            configuration_error: Some("camera disconnected".into()),
            ..Snapshot::default()
        };

        controller.sync(&snapshot);

        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.applied().cloned(), Some(acknowledged));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(controller.dirty());
        assert_eq!(controller.error(), Some("camera disconnected"));
    }

    #[test]
    fn matching_failed_and_rejected_terminal_acks_clear_pending_and_allow_retry_or_revert() {
        for status in [wire::ApplyStatus::Failed, wire::ApplyStatus::Rejected] {
            let acknowledged = DeviceSensorConfiguration::default();
            let mut rejected_draft = acknowledged.clone();
            rejected_draft.enable_output = false;
            let mut controller = DeviceControlsController::default();
            controller.rebase(9, rejected_draft.clone(), Some(acknowledged.clone()));
            controller
                .stage_pending_for_test(ConfigurationRequest::new(9, 2), rejected_draft.clone());
            let mut state = configuration_state(9, 2, 0, status);
            state.requested = rejected_draft.clone();
            state.error = Some(format!("{status:?} from the backend"));
            let mut snapshot = live_camera_snapshot(state);
            snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
                wire::RecordingPhase::Idle,
            )));
            snapshot.acknowledged_configuration = Some(acknowledged.clone());
            snapshot.configuration_error = Some(format!("{status:?} from the backend"));

            controller.sync(&snapshot);

            assert_eq!(controller.pending_request(), None);
            assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
            assert_eq!(controller.configuration(), Some(&rejected_draft));
            assert!(controller.dirty());
            assert_eq!(
                controller.error().map(str::to_owned),
                snapshot.configuration_error
            );
            let retry = controller.apply(&Supervisor::new(), &snapshot).unwrap_err();
            assert!(retry.contains("physical camera controls require"));
            assert_eq!(controller.pending_request(), None);
            controller.revert().unwrap();
            assert_eq!(controller.configuration(), Some(&acknowledged));
            assert!(!controller.dirty());
        }
    }

    #[test]
    fn unmatched_stale_ack_does_not_clear_a_newer_local_request_or_replace_shadow() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut stale_shadow = acknowledged.clone();
        stale_shadow.enable_output = false;
        let mut draft = acknowledged.clone();
        draft.mask_intersection_only = true;
        let mut controller = DeviceControlsController::default();
        controller.rebase(12, draft.clone(), Some(acknowledged.clone()));
        controller.stage_pending_for_test(ConfigurationRequest::new(12, 5), acknowledged.clone());
        let mut stale = configuration_state(12, 4, 4, wire::ApplyStatus::AppliedUnverified);
        stale.applied = Some(stale_shadow.clone());
        let mut snapshot = live_camera_snapshot(stale);
        snapshot.acknowledged_configuration = Some(stale_shadow);

        controller.sync(&snapshot);

        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(12, 5))
        );
        assert_eq!(controller.applied().cloned(), Some(acknowledged));
        assert_eq!(controller.configuration(), Some(&draft));
        assert!(controller.dirty());
    }

    #[test]
    fn compiled_defaults_are_available_only_for_supported_live_controls() {
        let native = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
        let unqualified = capabilities();
        for id in [
            wire::AttributeId::XMask,
            wire::AttributeId::YMask,
            wire::AttributeId::PixelMask,
            wire::AttributeId::MaskIntersectionOnly,
            wire::AttributeId::EnableOutput,
        ] {
            assert!(has_driver_default(&native, id), "{id:?}");
            assert!(!has_driver_default(&unqualified, id), "{id:?}");
        }
        for id in [
            wire::AttributeId::BiasDiffOn,
            wire::AttributeId::BiasDiffOff,
            wire::AttributeId::Clock,
            wire::AttributeId::EnableExternalTrigger,
            wire::AttributeId::RateLimiter,
            wire::AttributeId::RingLength,
        ] {
            assert!(!has_driver_default(&native, id), "{id:?}");
        }
    }

    #[test]
    fn staging_defaults_keeps_unqualified_biases_and_open_time_settings_unchanged() {
        let mut caps = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
        let pr = caps
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::BiasPr)
            .unwrap();
        pr.bounds.knowledge = wire::ConstraintKnowledge::Unknown;
        pr.bounds.minimum = None;
        pr.bounds.maximum = None;
        let output = caps
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::EnableOutput)
            .unwrap();
        output.writable = false;
        let trigger = caps
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::EnableExternalTrigger)
            .unwrap();
        trigger.default_value = None;
        let clock = caps
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::Clock)
            .unwrap();
        clock.change_mode = wire::ChangeMode::ReopenRequired;

        let mut draft = DeviceSensorConfiguration::default();
        draft.biases.pr = 42;
        draft.biases.fo = 42;
        draft.x_mask = vec![1; 20];
        draft.y_mask = vec![1; 12];
        draft.pixel_mask = vec![0; 21];
        draft.pixel_mask[0] = 42;
        draft.enable_output = false;
        draft.enable_external_trigger = false;
        draft.clock = wire::ClockValue::External;
        draft.rate_limiter = Some(RateLimiter {
            reference_period_us: 1,
            maximum_events_per_period: 1,
        });
        let mut controller = DeviceControlsController::default();
        controller.rebase(3, draft, None);
        let mut snapshot =
            live_camera_snapshot(configuration_state(3, 1, 0, wire::ApplyStatus::Pending));
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        snapshot.device_capabilities = Some(caps);

        controller.stage_driver_defaults(&snapshot).unwrap();

        let staged = controller.configuration().unwrap();
        assert_eq!(staged.biases.pr, 42);
        assert_eq!(staged.biases.fo, 42);
        assert_eq!(staged.x_mask, vec![0; 20]);
        assert_eq!(staged.y_mask, vec![0; 12]);
        assert_eq!(staged.pixel_mask, vec![0; 21]);
        assert!(!staged.enable_output);
        assert!(!staged.enable_external_trigger);
        assert_eq!(staged.clock, wire::ClockValue::External);
        assert_eq!(
            staged.rate_limiter,
            Some(RateLimiter {
                reference_period_us: 1,
                maximum_events_per_period: 1,
            })
        );
        assert!(!has_driver_default(
            &capabilities(),
            wire::AttributeId::BiasFo
        ));
        assert!(!has_driver_default(
            &capabilities(),
            wire::AttributeId::Clock
        ));
        assert!(!has_driver_default(
            &capabilities(),
            wire::AttributeId::EnableExternalTrigger
        ));
        assert!(!has_driver_default(
            &capabilities(),
            wire::AttributeId::RateLimiter
        ));
        assert!(controller.dirty());
    }

    #[test]
    fn transport_projection_uses_active_values_and_keeps_descriptor_defaults_separate() {
        let transport = configuration::TransportOptions {
            iterator_timeout_seconds: Some(0.5),
            raw: true,
            serial_selector: Some("camera-serial".into()),
            address_selector: Some("usb:3".into()),
            ring: configuration::RingConfiguration {
                buffer_length: 262144,
                ring_length: 8192,
                parallel_submissions: 64,
            },
            iterator_maximum_raw_packets: 128,
        };
        assert_eq!(
            transport_value(&transport, wire::AttributeId::RingBufferLength).as_deref(),
            Some("262144")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::RingLength).as_deref(),
            Some("8192")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::ParallelSubmissions).as_deref(),
            Some("64")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::IteratorMaximumRawPackets).as_deref(),
            Some("128")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::IteratorTimeout).as_deref(),
            Some("0.5 s")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::RawPackets).as_deref(),
            Some("true")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::SerialSelector).as_deref(),
            Some("camera-serial")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::AddressSelector).as_deref(),
            Some("usb:3")
        );
        let caps = capabilities();
        let default = caps
            .attributes
            .iter()
            .find(|attribute| attribute.id == wire::AttributeId::RingBufferLength)
            .unwrap();
        assert_eq!(
            format_descriptor_default(default),
            "UInt64(32768), host transport default"
        );
    }

    #[test]
    fn generation_rebase_discards_dirty_draft_and_revert_uses_acknowledged_shadow() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut changed = acknowledged.clone();
        changed.enable_output = false;
        let mut controller = DeviceControlsController::default();
        controller.rebase(10, changed, Some(acknowledged.clone()));
        controller.rebase(
            11,
            DeviceSensorConfiguration::default(),
            Some(acknowledged.clone()),
        );
        assert_eq!(controller.generation(), Some(11));
        assert!(!controller.dirty());
        let mut edited = controller.configuration().unwrap().clone();
        edited.enable_output = false;
        controller.set_draft_for_test(edited);
        controller.revert().unwrap();
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert!(!controller.dirty());
    }

    #[test]
    fn settings_camera_controls_apply_path_reaches_the_real_supervisor_method() {
        let supervisor = Supervisor::new();
        let mut snapshot = Snapshot {
            source: Some(Source::Camera),
            phase: Phase::Running,
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(
                wire::RecordingPhase::Idle,
            ))),
            ..Default::default()
        };
        snapshot.configuration_state = Some(configuration::ConfigurationState {
            session_generation: 1,
            request_id: 1,
            requested: DeviceSensorConfiguration::default(),
            current: None,
            current_origin: wire::ValueOrigin::Unknown,
            applied: None,
            applied_origin: wire::ValueOrigin::Unknown,
            apply_status: wire::ApplyStatus::Pending,
            readback_mode: wire::ReadbackMode::Unavailable,
            acknowledged_request_id: 0,
            transport: configuration::TransportOptions::default(),
            visualization: configuration::VisualizationSettings::default(),
            recording: configuration::RecordingState::default(),
            error: None,
        });
        let mut controller = DeviceControlsController::default();
        controller.rebase(1, DeviceSensorConfiguration::default(), None);
        controller
            .update(|configuration| configuration.pixel_mask[0] = 1)
            .unwrap();
        let result = controller.apply(&supervisor, &snapshot);
        assert!(
            result
                .unwrap_err()
                .contains("physical camera controls require a ready, active camera")
        );
        assert!(
            supervisor
                .snapshot()
                .pending_configuration_request
                .is_none()
        );
    }

    fn hot_pixel_report(
        generation: u64,
        status: wire::HotPixelBaselineStatus,
        sampled_event_count: u64,
        median_rate_hz: f64,
        threshold_rate_hz: f64,
        candidates: Vec<HotPixelCandidateReport>,
        overflow_count: u32,
    ) -> HotPixelBaselineReport {
        let profile = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
        HotPixelBaselineReport {
            status,
            generation,
            sensor_width: profile.mask.sensor_width,
            sensor_height: profile.mask.sensor_height,
            start_sensor_time_us: 1_000,
            end_sensor_time_us: 10_001_000,
            window_duration_us: 10_000_000,
            sampled_event_count,
            median_rate_hz,
            threshold_rate_hz,
            candidate_count: candidates.len() as u32,
            overflow_count,
            candidates,
            profile: HotPixelProfileState::Active(profile),
            pixel_mask: vec![0; profile.mask.word_count],
        }
    }

    fn hot_pixel_candidate(
        x: u16,
        y: u16,
        event_count: u64,
        rate_hz: f64,
    ) -> HotPixelCandidateReport {
        HotPixelCandidateReport {
            x,
            y,
            event_count,
            rate_hz,
        }
    }

    fn hot_pixel_ready_snapshot(report: HotPixelBaselineReport) -> Snapshot {
        let configuration = DeviceSensorConfiguration::default();
        let mut state = configuration_state(51, 2, 2, wire::ApplyStatus::AppliedUnverified);
        state.requested = configuration.clone();
        state.current = Some(configuration.clone());
        state.current_origin = wire::ValueOrigin::ApplicationShadow;
        state.applied = Some(configuration.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        state.readback_mode = wire::ReadbackMode::ApplicationShadow;
        let mut snapshot = live_camera_snapshot(state);
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        snapshot.acknowledged_configuration = Some(configuration);
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        snapshot.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Completed {
            report: report.clone(),
        };
        snapshot.hot_pixel.next_generation = report.generation.saturating_add(1);
        snapshot.hot_pixel.latest_report = Some(report);
        snapshot
    }

    fn decode_hot_pixel_slot(words: &[u64], slot: usize, profile: PixelMaskProfile) -> u64 {
        profile.read_entry(words, slot).unwrap_or(0)
    }

    fn alternate_hot_pixel_profile() -> HotPixelProfile {
        HotPixelProfile {
            mask: PixelMaskProfile {
                sensor_width: 320,
                sensor_height: 240,
                maximum_entries: 32,
                code_bits: 17,
                word_count: 9,
                word_bits: 64,
                encoding: PixelMaskEncoding::RowMajorCode { index_offset: 1 },
            },
            detection: native_stream_types::HotPixelDetectionProfile {
                median_multiplier: 25,
                minimum_events: 2,
                candidate_limit: 5,
                baseline_window: Duration::from_secs(2),
            },
        }
    }

    #[test]
    fn hot_pixel_profile_labels_report_evk4_and_alternate_geometry_and_limits() {
        let evk4 = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
        let evk4_copy = hot_pixel_profile_summary(evk4);
        assert!(evk4_copy.contains("1280 × 720"), "{evk4_copy}");
        assert!(evk4_copy.contains("64-entry"), "{evk4_copy}");
        assert!(evk4_copy.contains("21-word"), "{evk4_copy}");
        assert!(evk4_copy.contains("100 × median"), "{evk4_copy}");
        assert!(evk4_copy.contains("10 s baseline"), "{evk4_copy}");
        assert_eq!(hot_pixel_selection_limit(evk4), 64);

        let alternate = alternate_hot_pixel_profile();
        let alternate_copy = hot_pixel_profile_summary(alternate);
        assert!(alternate_copy.contains("320 × 240"), "{alternate_copy}");
        assert!(alternate_copy.contains("32-entry"), "{alternate_copy}");
        assert!(alternate_copy.contains("9-word"), "{alternate_copy}");
        assert!(alternate_copy.contains("25 × median"), "{alternate_copy}");
        assert!(alternate_copy.contains("2 s baseline"), "{alternate_copy}");
        assert_eq!(hot_pixel_selection_limit(alternate), 32);
    }

    #[test]
    fn hot_pixel_summary_uses_adaptive_window_count_and_rate_units() {
        let report = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            5_000,
            2_500.0,
            25_000.0,
            vec![hot_pixel_candidate(1, 1, 1_200, 600.0)],
            0,
        );
        let text = hot_pixel_summary_text(&report, 7, &BTreeSet::new());
        assert!(text.contains("Window: 10 s (sensor clock)"), "{text}");
        assert!(text.contains("Sampled events: 5.0 k"), "{text}");
        assert!(text.contains("Median pixel rate: 2.5 kHz"), "{text}");
        assert!(
            text.contains("Median pixel rate: 2.5 kHz. Threshold (100 × median): 25.0 kHz"),
            "{text}"
        );
        assert!(
            text.contains("Dominant pixel: (1, 1), 1.2 k events, 600 Hz"),
            "{text}"
        );
    }

    #[test]
    fn hot_pixel_legacy_and_unsupported_profiles_are_refused_explicitly() {
        let mut legacy = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000,
            1.0,
            100.0,
            Vec::new(),
            0,
        );
        legacy.profile = HotPixelProfileState::Legacy;
        legacy.pixel_mask.clear();
        let HotPixelReportAssessment::Blocked { reason, .. } =
            hot_pixel_report_assessment(Some(&legacy), 7)
        else {
            panic!("legacy profile must be refused");
        };
        assert!(reason.contains("legacy"), "{reason}");

        let alternate = alternate_hot_pixel_profile();
        let mut unsupported = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000,
            1.0,
            100.0,
            Vec::new(),
            0,
        );
        unsupported.profile = HotPixelProfileState::Unsupported {
            mask: native_stream_types::PixelMaskProfile {
                encoding: PixelMaskEncoding::Unsupported,
                maximum_entries: 0,
                code_bits: 0,
                word_count: 0,
                word_bits: 0,
                ..alternate.mask
            },
            detection: alternate.detection,
        };
        unsupported.pixel_mask.clear();
        let HotPixelReportAssessment::Blocked { reason, .. } =
            hot_pixel_report_assessment(Some(&unsupported), 7)
        else {
            panic!("unsupported profile must be refused");
        };
        assert!(reason.contains("unsupported"), "{reason}");

        let mut snapshot = hot_pixel_ready_snapshot(hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000,
            1.0,
            100.0,
            Vec::new(),
            0,
        ));
        snapshot.hot_pixel.latest_report = None;
        snapshot
            .device_capabilities
            .as_mut()
            .unwrap()
            .hot_pixel_profile = HotPixelProfileState::Legacy;
        assert!(
            hot_pixel_start_reason(&snapshot)
                .unwrap()
                .to_ascii_lowercase()
                .contains("legacy")
        );
        snapshot
            .device_capabilities
            .as_mut()
            .unwrap()
            .hot_pixel_profile = unsupported.profile;
        assert!(
            hot_pixel_start_reason(&snapshot)
                .unwrap()
                .contains("unsupported")
        );
    }

    #[test]
    fn hot_pixel_assessment_rejects_degenerate_and_flooded_baselines() {
        let candidate = hot_pixel_candidate(1167, 601, 900_000, 90_000.0);
        let healthy = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000_000,
            2.5,
            250.0,
            vec![candidate],
            0,
        );
        assert_eq!(
            hot_pixel_report_assessment(Some(&healthy), 7),
            HotPixelReportAssessment::Selectable
        );

        let empty = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            0,
            0.0,
            0.0,
            Vec::new(),
            0,
        );
        let HotPixelReportAssessment::Blocked { reason, .. } =
            hot_pixel_report_assessment(Some(&empty), 7)
        else {
            panic!("empty baseline must be blocked");
        };
        assert!(reason.contains("no sensor events"));

        let zero_median = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            12_000,
            0.0,
            0.0,
            vec![candidate],
            0,
        );
        let HotPixelReportAssessment::Blocked { reason, .. } =
            hot_pixel_report_assessment(Some(&zero_median), 7)
        else {
            panic!("zero median must be blocked");
        };
        assert!(reason.contains("median"));

        let flood = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000_000,
            2.5,
            250.0,
            vec![candidate],
            12_043,
        );
        let HotPixelReportAssessment::Blocked { reason, .. } =
            hot_pixel_report_assessment(Some(&flood), 7)
        else {
            panic!("candidate flood must be blocked");
        };
        assert!(reason.contains("beyond the 64 candidate slots"));
    }

    #[test]
    fn hot_pixel_assessment_shows_stale_cancelled_rejected_and_no_candidate_states() {
        let completed = hot_pixel_report(
            6,
            wire::HotPixelBaselineStatus::Completed,
            1_000,
            1.0,
            100.0,
            vec![hot_pixel_candidate(1, 1, 500, 50.0)],
            0,
        );
        assert_eq!(
            hot_pixel_report_assessment(Some(&completed), 7),
            HotPixelReportAssessment::Stale {
                report_generation: 6,
                requested_generation: 7
            }
        );
        let cancelled = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Cancelled,
            0,
            0.0,
            0.0,
            Vec::new(),
            0,
        );
        assert_eq!(
            hot_pixel_report_assessment(Some(&cancelled), 7),
            HotPixelReportAssessment::Cancelled { generation: 7 }
        );
        let rejected = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::RejectedNotIdle,
            0,
            0.0,
            0.0,
            Vec::new(),
            0,
        );
        assert!(matches!(
            hot_pixel_report_assessment(Some(&rejected), 7),
            HotPixelReportAssessment::Rejected { .. }
        ));
        let no_candidates = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000,
            1.0,
            100.0,
            Vec::new(),
            0,
        );
        assert_eq!(
            hot_pixel_report_assessment(Some(&no_candidates), 7),
            HotPixelReportAssessment::NoCandidates
        );
    }

    #[test]
    fn hot_pixel_workflow_cancels_and_reports_when_the_source_is_no_longer_ready() {
        let report = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Running,
            0,
            0.0,
            0.0,
            Vec::new(),
            0,
        );
        let mut snapshot = hot_pixel_ready_snapshot(report);
        snapshot.phase = Phase::Stopping;
        snapshot.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Running {
            generation: 7,
            stop_requested: false,
        };
        let supervisor = Supervisor::new();
        let receiver = supervisor.install_test_control_channel(snapshot.clone());
        let mut workflow = HotPixelBaselineWorkflow::default();

        sync_hot_pixel_workflow(&mut workflow, &snapshot, &supervisor);

        assert!(
            workflow.message.contains("generation 7 was cancelled"),
            "unexpected message: {}",
            workflow.message
        );
        assert!(
            workflow.message.contains("source stopped being ready"),
            "unexpected message: {}",
            workflow.message
        );
        let cancellation = supervisor.snapshot().hot_pixel.cancellation().unwrap();
        assert_eq!(cancellation.generation, 7);
        assert_eq!(
            cancellation.reason,
            HotPixelBaselineCancellationReason::SourceNotReady
        );
        let crate::process_supervisor::Control::HotPixelBaseline(packet, generation) =
            receiver.try_recv().unwrap()
        else {
            panic!("source loss did not issue a hot-pixel stop");
        };
        assert_eq!(generation, 7);
        let envelope = capture_protocol_core::decode_envelope(&packet).unwrap();
        assert_eq!(
            envelope.payload_as_command().unwrap().kind(),
            wire::CommandKind::StopHotPixelBaseline
        );
        let cancelled = supervisor.snapshot();
        assert_eq!(cancelled.hot_pixel.awaiting_generation(), None);
        assert_eq!(
            cancelled.hot_pixel.latest_report.as_ref().unwrap().status,
            wire::HotPixelBaselineStatus::Cancelled
        );
        assert_eq!(
            hot_pixel_report_assessment(
                cancelled.hot_pixel.latest_report.as_ref(),
                cancelled.hot_pixel.requested_generation()
            ),
            HotPixelReportAssessment::Cancelled { generation: 7 }
        );
    }

    #[test]
    fn hot_pixel_mask_words_pack_evk4_codes_and_tail_slot_from_the_profile() {
        let profile = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
        let first = hot_pixel_candidate(1167, 601, 10, 1.0);
        let second = hot_pixel_candidate(0, 0, 9, 1.0);
        let third = hot_pixel_candidate(1279, 719, 8, 1.0);
        let words = hot_pixel_mask_words(&[&first, &second, &third], profile).unwrap();
        assert_eq!(words.len(), profile.mask.word_count);
        assert_eq!(decode_hot_pixel_slot(&words, 0, profile.mask), 770_448);
        assert_eq!(decode_hot_pixel_slot(&words, 1, profile.mask), 1);
        assert_eq!(
            decode_hot_pixel_slot(&words, 2, profile.mask),
            719 * 1280 + 1279 + 1
        );
        for slot in 3..profile.mask.maximum_entries {
            assert_eq!(
                decode_hot_pixel_slot(&words, slot, profile.mask),
                0,
                "slot {slot}"
            );
        }

        let candidates = (0_u16..64)
            .map(|index| hot_pixel_candidate(index, 0, 1, 1.0))
            .collect::<Vec<_>>();
        let selected = candidates.iter().collect::<Vec<_>>();
        let words = hot_pixel_mask_words(&selected, profile).unwrap();
        assert_eq!(decode_hot_pixel_slot(&words, 63, profile.mask), 64);

        let duplicate = hot_pixel_candidate(1167, 601, 10, 1.0);
        assert!(hot_pixel_mask_words(&[&first, &duplicate], profile).is_err());
        let outside = hot_pixel_candidate(1280, 0, 10, 1.0);
        assert!(hot_pixel_mask_words(&[&outside], profile).is_err());
        assert!(hot_pixel_mask_words(&[], profile).is_err());
    }

    #[test]
    fn hot_pixel_mask_words_follow_the_alternate_profile_and_reject_a_profile_sized_overflow() {
        let profile = alternate_hot_pixel_profile();
        let corner = hot_pixel_candidate(319, 239, 10, 1.0);
        let words = hot_pixel_mask_words(&[&corner], profile).unwrap();
        assert_eq!(words.len(), profile.mask.word_count);
        assert_eq!(decode_hot_pixel_slot(&words, 0, profile.mask), 76_800);

        let candidates = (0_u16..=32)
            .map(|index| hot_pixel_candidate(index, 0, 1, 1.0))
            .collect::<Vec<_>>();
        let selected = candidates.iter().collect::<Vec<_>>();
        let overflow = hot_pixel_mask_words(&selected, profile).unwrap_err();
        assert!(
            overflow.contains("32-slot mask"),
            "unexpected overflow error: {overflow}"
        );
        assert_eq!(hot_pixel_selection_limit(profile), 32);

        let mut workflow = HotPixelBaselineWorkflow {
            profile: Some(profile),
            ..HotPixelBaselineWorkflow::default()
        };
        for index in 0_u16..=32 {
            workflow.toggle_candidate(index, 0);
        }
        assert_eq!(workflow.selection.len(), 32);
    }

    #[test]
    fn hot_pixel_apply_requires_selection_review_and_an_idle_camera() {
        let candidate = hot_pixel_candidate(1167, 601, 900_000, 90_000.0);
        let report = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000_000,
            2.5,
            250.0,
            vec![candidate],
            0,
        );
        let snapshot = hot_pixel_ready_snapshot(report.clone());
        let configuration = DeviceSensorConfiguration::default();
        let mut controller = DeviceControlsController::default();
        controller.rebase(51, configuration.clone(), Some(configuration));
        let assessment = hot_pixel_report_assessment(Some(&report), 7);
        let mut selection = BTreeSet::new();
        assert!(
            hot_pixel_apply_reason(
                &snapshot,
                &controller,
                HotPixelReview::Confirmed,
                &selection,
                &assessment
            )
            .unwrap()
            .contains("Select at least one")
        );
        selection.insert((1167, 601));
        assert!(
            hot_pixel_apply_reason(
                &snapshot,
                &controller,
                HotPixelReview::Pending,
                &selection,
                &assessment
            )
            .unwrap()
            .contains("Confirm")
        );
        assert_eq!(
            hot_pixel_apply_reason(
                &snapshot,
                &controller,
                HotPixelReview::Confirmed,
                &selection,
                &assessment
            ),
            None
        );

        let mut recording = snapshot.clone();
        recording.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Recording,
        )));
        assert!(
            hot_pixel_apply_reason(
                &recording,
                &controller,
                HotPixelReview::Confirmed,
                &selection,
                &assessment
            )
            .unwrap()
            .contains("Stop recording")
        );

        controller.update(|draft| draft.biases.diff_on = 9).unwrap();
        assert!(
            hot_pixel_apply_reason(
                &snapshot,
                &controller,
                HotPixelReview::Confirmed,
                &selection,
                &assessment
            )
            .unwrap()
            .contains("other staged")
        );

        let stale = hot_pixel_report_assessment(Some(&report), 8);
        assert!(
            hot_pixel_apply_reason(
                &snapshot,
                &controller,
                HotPixelReview::Confirmed,
                &selection,
                &stale
            )
            .unwrap()
            .contains("stale")
        );

        let mut measuring = snapshot.clone();
        measuring.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Running {
            generation: 7,
            stop_requested: false,
        };
        assert!(!writes_allowed(&measuring));
        assert!(
            sensor_write_lock_reason(&measuring)
                .unwrap()
                .contains("hot-pixel baseline")
        );
        assert!(hot_pixel_start_reason(&measuring).is_none());

        let mut pending = snapshot.clone();
        pending.pending_configuration_request = Some((51, 3));
        assert!(
            hot_pixel_start_reason(&pending)
                .unwrap()
                .contains("pending camera configuration")
        );
    }

    #[test]
    fn hot_pixel_review_resets_whenever_the_selection_or_report_changes() {
        let mut workflow = HotPixelBaselineWorkflow {
            profile: Some(native_stream_types::EVK4_HOT_PIXEL_PROFILE),
            ..HotPixelBaselineWorkflow::default()
        };
        assert_eq!(workflow.review, HotPixelReview::Pending);
        workflow.review.toggle();
        assert_eq!(workflow.review, HotPixelReview::Confirmed);
        workflow.toggle_candidate(1167, 601);
        assert_eq!(workflow.review, HotPixelReview::Pending);
        workflow.review.toggle();
        workflow.clear_selection();
        assert_eq!(workflow.review, HotPixelReview::Pending);
        assert!(workflow.selection.is_empty());
    }

    #[gpui::test]
    async fn mounted_hot_pixel_check_starts_and_stops_a_bounded_idle_baseline(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let receiver = supervisor.install_test_control_channel(Snapshot {
            phase: Phase::Running,
            source: Some(Source::Camera),
            camera_ready: true,
            device_capabilities: Some(
                configuration::evk4_device_capabilities("0.17.0", None).unwrap(),
            ),
            diagnostics: Some(diagnostics_with_recording_phase(Some(
                wire::RecordingPhase::Idle,
            ))),
            ..Snapshot::default()
        });
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| DeviceControlsWindow::new(supervisor, window, cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        view.update(window_cx, |view, cx| {
            view.start_hot_pixel_baseline(cx);
        });
        let crate::process_supervisor::Control::HotPixelBaseline(packet, generation) =
            receiver.try_recv().unwrap()
        else {
            panic!("camera controls did not route the hot-pixel start command");
        };
        assert_eq!(generation, 1);
        let envelope = capture_protocol_core::decode_envelope(&packet).unwrap();
        assert_eq!(
            envelope.payload_as_command().unwrap().kind(),
            wire::CommandKind::StartHotPixelBaseline
        );
        let snapshot = view.read_with(window_cx, |view, _| view.supervisor.snapshot());
        assert_eq!(snapshot.hot_pixel.awaiting_generation(), Some(1));
        let message = view.read_with(window_cx, |view, _| view.message.clone());
        assert!(
            message.contains("Measuring for up to 10 s"),
            "unexpected message: {message}"
        );

        view.update(window_cx, |view, cx| {
            view.stop_hot_pixel_baseline(cx);
        });
        let crate::process_supervisor::Control::HotPixelBaseline(packet, generation) =
            receiver.try_recv().unwrap()
        else {
            panic!("camera controls did not route the hot-pixel stop command");
        };
        assert_eq!(generation, 1);
        let envelope = capture_protocol_core::decode_envelope(&packet).unwrap();
        assert_eq!(
            envelope.payload_as_command().unwrap().kind(),
            wire::CommandKind::StopHotPixelBaseline
        );
    }

    #[gpui::test]
    async fn mounted_hot_pixel_apply_submits_only_selected_slots_through_the_configuration_request(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let report = hot_pixel_report(
            9,
            wire::HotPixelBaselineStatus::Completed,
            10_000,
            1.0,
            100.0,
            vec![
                hot_pixel_candidate(1167, 601, 9_000, 900.0),
                hot_pixel_candidate(10, 20, 500, 50.0),
            ],
            0,
        );
        let receiver = supervisor.install_test_control_channel(hot_pixel_ready_snapshot(report));
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| DeviceControlsWindow::new(supervisor, window, cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        view.update(window_cx, |view, cx| {
            view.hot_pixel.selection.insert((1167, 601));
            view.hot_pixel.review = HotPixelReview::Confirmed;
            view.apply_hot_pixel_mask(cx);
        });
        let crate::process_supervisor::Control::Configuration(packet, generation, request_id) =
            receiver.try_recv().unwrap()
        else {
            panic!("hot-pixel apply did not use the camera configuration request route");
        };
        assert_eq!((generation, request_id), (51, 3));
        let decoded =
            configuration::decode_configuration_state(&packet, Some(51), Some(2), None).unwrap();
        let profile = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
        let mut expected = vec![0_u64; profile.mask.word_count];
        profile
            .mask
            .place_pixel(&mut expected, 0, 1167, 601)
            .unwrap();
        assert_eq!(decoded.requested.pixel_mask, expected);
        let message = view.read_with(window_cx, |view, _| view.message.clone());
        assert!(
            message.contains("Submitted request 3 with 1 selected hot-pixel slot(s)"),
            "unexpected message: {message}"
        );
    }

    fn layout_snapshot(recording: wire::RecordingPhase) -> Snapshot {
        let configuration = DeviceSensorConfiguration {
            x_mask: vec![u64::MAX; 20],
            y_mask: {
                let mut mask = vec![u64::MAX; 12];
                mask[11] = 0xFFFF;
                mask
            },
            pixel_mask: vec![0; 21],
            ..DeviceSensorConfiguration::default()
        };
        let mut state = configuration_state(91, 2, 1, wire::ApplyStatus::AppliedUnverified);
        state.requested = configuration.clone();
        state.current = Some(configuration.clone());
        state.current_origin = wire::ValueOrigin::ApplicationShadow;
        state.applied = Some(configuration.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        state.readback_mode = wire::ReadbackMode::ApplicationShadow;
        let mut snapshot = live_camera_snapshot(state);
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        snapshot.acknowledged_configuration = Some(configuration);
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(recording)));
        snapshot
    }

    #[gpui::test]
    async fn mounted_long_mask_vectors_copy_exactly(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let snapshot = layout_snapshot(wire::RecordingPhase::Idle);
        let supervisor = Supervisor::new();
        let _receiver = supervisor.install_test_control_channel(snapshot);
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| DeviceControlsWindow::new(supervisor, window, cx));
        window_cx.run_until_parked();
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.update(|_, cx| {
            view.update(cx, |view, cx| view.copy_mask(EditTarget::XMask, cx));
        });
        let copied = window_cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap());
        assert_eq!(copied, join_mask_words(&[u64::MAX; 20]));
        assert_eq!(copied.matches(',').count(), 19);
    }

    #[test]
    fn footer_availability_reports_actionable_reasons_and_matches_controller_gates() {
        let configuration = DeviceSensorConfiguration::default();
        let mut state = configuration_state(12, 2, 1, wire::ApplyStatus::AppliedUnverified);
        state.requested = configuration.clone();
        state.current = Some(configuration.clone());
        state.current_origin = wire::ValueOrigin::ApplicationShadow;
        state.applied = Some(configuration.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        let mut snapshot = live_camera_snapshot(state);
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        snapshot.acknowledged_configuration = Some(configuration.clone());
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        let mut controller = DeviceControlsController::default();
        controller.rebase(12, configuration.clone(), Some(configuration.clone()));
        let (apply, revert) = sensor_action_availability(&snapshot, &controller);
        assert!(!apply.is_ready());
        assert!(apply.reason().unwrap().contains("No draft changes"));
        assert!(!revert.is_ready());
        assert!(revert.reason().unwrap().contains("already matches"));

        controller.update(|draft| draft.biases.diff_on = 9).unwrap();
        let (apply, revert) = sensor_action_availability(&snapshot, &controller);
        assert!(apply.is_ready() && apply.reason().is_none());
        assert!(revert.is_ready() && revert.reason().is_none());

        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Recording,
        )));
        let (apply, revert) = sensor_action_availability(&snapshot, &controller);
        assert!(!apply.is_ready() && !revert.is_ready());
        assert!(apply.reason().unwrap().contains("Stop recording"));
        assert_eq!(apply.reason(), revert.reason());
        assert!(
            sensor_write_lock_reason(&snapshot)
                .unwrap()
                .contains("Stop recording")
        );

        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        snapshot.source = Some(Source::Replay);
        assert!(
            sensor_write_lock_reason(&snapshot)
                .unwrap()
                .contains("replay")
        );
        snapshot.source = Some(Source::Synthetic);
        assert!(
            sensor_write_lock_reason(&snapshot)
                .unwrap()
                .contains("synthetic")
        );
        snapshot.source = Some(Source::Camera);
        snapshot.phase = Phase::Starting;
        assert!(
            sensor_write_lock_reason(&snapshot)
                .unwrap()
                .contains("finish connecting")
        );
        snapshot.phase = Phase::Running;
        snapshot.diagnostics = None;
        assert!(
            sensor_write_lock_reason(&snapshot)
                .unwrap()
                .contains("confirmed idle")
        );
    }

    #[test]
    fn configuration_session_owns_the_applied_baseline_and_error_precedence() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut requested = acknowledged.clone();
        requested.enable_output = false;
        let mut controller = DeviceControlsController::default();
        assert_eq!(controller.generation(), None);
        assert!(controller.applied().is_none());
        assert!(controller.configuration().is_none());
        assert!(!controller.dirty());

        controller.rebase(7, acknowledged.clone(), None);
        assert_eq!(controller.generation(), Some(7));
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert!(controller.applied().is_none());
        assert!(!controller.dirty());
        assert!(
            controller
                .revert()
                .unwrap_err()
                .contains("No confirmed configuration")
        );

        controller.set_draft_for_test(requested.clone());
        assert!(controller.dirty());
        controller.rebase(7, acknowledged.clone(), Some(acknowledged.clone()));
        assert_eq!(controller.applied(), Some(&acknowledged));
        assert!(!controller.dirty());
        controller.set_draft_for_test(requested.clone());
        assert!(controller.dirty());
        controller.revert().unwrap();
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert!(!controller.dirty());

        let request = ConfigurationRequest::new(7, 2);
        controller.set_draft_for_test(requested.clone());
        controller.stage_pending_for_test(request, requested.clone());
        assert_eq!(controller.pending_request(), Some(request));
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.session.expected(), Some(&requested));
        assert_eq!(controller.session.request(), Some(request));
        controller.stage_submitted_for_test(request, requested.clone());
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), Some(request));

        controller.sync_without_camera_configuration(&Snapshot {
            configuration_error: Some("camera disconnected".into()),
            ..Snapshot::default()
        });
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.failed_request(), Some(request));
        assert_eq!(
            controller.error(),
            Some(
                "Camera session ended while a submitted configuration remained unverified. The last acknowledged configuration is retained."
            )
        );
        assert_eq!(controller.applied(), Some(&acknowledged));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(controller.dirty());

        controller.session.set_notice(Some("newer notice".into()));
        assert_eq!(
            controller.error(),
            Some(
                "Camera session ended while a submitted configuration remained unverified. The last acknowledged configuration is retained."
            )
        );
    }

    #[test]
    fn configuration_request_phase_switches_from_pending_to_submitted_without_overlap() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut controller = DeviceControlsController::default();
        controller.rebase(60, acknowledged.clone(), Some(acknowledged.clone()));
        controller.stage_pending_for_test(ConfigurationRequest::new(60, 2), acknowledged.clone());
        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(60, 2))
        );
        assert_eq!(controller.submitted_request(), None);

        controller.stage_submitted_for_test(ConfigurationRequest::new(60, 2), acknowledged.clone());
        assert_eq!(controller.pending_request(), None);
        assert_eq!(
            controller.submitted_request(),
            Some(ConfigurationRequest::new(60, 2))
        );

        let mut requested = acknowledged.clone();
        requested.enable_output = false;
        let mut newer = configuration_state(60, 3, 2, wire::ApplyStatus::Pending);
        newer.requested = requested.clone();
        let snapshot = camera_request_snapshot(newer, acknowledged, Some((60, 3)));
        controller.sync(&snapshot);

        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(60, 3))
        );
        assert_eq!(controller.submitted_request(), None);
        assert!(
            !(controller.pending_request().is_some() && controller.submitted_request().is_some())
        );
        assert_eq!(controller.configuration(), Some(&requested));
    }

    #[test]
    fn camera_disconnect_then_reconnect_rebases_the_failed_request_and_preserves_recovery() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut requested = acknowledged.clone();
        requested.enable_output = false;
        let mut controller = DeviceControlsController::default();
        controller.rebase(63, acknowledged.clone(), Some(acknowledged.clone()));
        controller.set_draft_for_test(requested.clone());
        controller.stage_pending_for_test(ConfigurationRequest::new(63, 2), requested.clone());

        let disconnected = Snapshot {
            phase: Phase::Error,
            source: Some(Source::Camera),
            configuration_error: Some("camera disconnected".into()),
            ..Snapshot::default()
        };
        controller.sync(&disconnected);

        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), None);
        assert!(matches!(
            controller.session,
            ConfigurationSession::Ready {
                request: ConfigurationRequestPhase::Failed { .. },
                ..
            }
        ));
        assert_eq!(
            controller.failed_request(),
            Some(ConfigurationRequest::new(63, 2))
        );
        assert_eq!(controller.error(), Some("camera disconnected"));
        assert!(controller.dirty());

        let mut fresh_state = configuration_state(64, 1, 1, wire::ApplyStatus::AppliedUnverified);
        fresh_state.current = Some(acknowledged.clone());
        fresh_state.current_origin = wire::ValueOrigin::ApplicationShadow;
        fresh_state.applied = Some(acknowledged.clone());
        fresh_state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        let fresh = camera_request_snapshot(fresh_state, acknowledged.clone(), None);
        controller.sync(&fresh);

        assert_eq!(controller.generation(), Some(64));
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert_eq!(controller.error(), None);
        assert!(!controller.dirty());
        controller
            .update(|configuration| configuration.enable_output = false)
            .unwrap();
        assert!(controller.may_apply_live(&fresh));
    }
}

#[cfg(test)]
mod event_subscription_tests {
    use super::{Snapshot, SnapshotSubscription, Supervisor, open_window_task};
    use crate::process_supervisor::Launch;
    use gpui::TestAppContext;
    use std::{
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    const READY_MARKER: &str = "device-controls-supervisor-ready";

    async fn wait_for_snapshot(
        supervisor: &Supervisor,
        subscription: &SnapshotSubscription,
        predicate: impl Fn(&Snapshot) -> bool,
    ) -> Snapshot {
        loop {
            let snapshot = supervisor.snapshot();
            if predicate(&snapshot) {
                return snapshot;
            }
            assert!(
                subscription.changed().await,
                "supervisor subscription closed"
            );
        }
    }

    #[gpui::test]
    async fn camera_controls_window_notifies_from_real_supervisor_events(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let window = cx
            .update(|app| open_window_task(supervisor.clone(), app))
            .await
            .unwrap();
        let root = window.root(cx).unwrap();
        let ready_updates = Arc::new(AtomicUsize::new(0));
        let terminal_updates = Arc::new(AtomicUsize::new(0));
        let observed_supervisor = supervisor.clone();
        let ready_updates_in_observer = ready_updates.clone();
        let terminal_updates_in_observer = terminal_updates.clone();
        let observation = cx.update(|app| {
            app.observe(&root, move |_, _| {
                let snapshot = observed_supervisor.snapshot();
                if snapshot.stderr.contains(READY_MARKER) {
                    ready_updates_in_observer.fetch_add(1, Ordering::Relaxed);
                }
                if matches!(snapshot.phase, crate::process_supervisor::Phase::Completed) {
                    terminal_updates_in_observer.fetch_add(1, Ordering::Relaxed);
                }
            })
        });
        let ready_subscription = supervisor.subscribe();
        cx.run_until_parked();
        let fixture = std::env::var_os("PROPHESEE_SOURCE_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
            .join("target")
            .join("debug")
            .join("supervisor_fixture");
        supervisor
            .start(Launch {
                program: fixture,
                args: vec![
                    "--completed-worker".into(),
                    "--ready".into(),
                    READY_MARKER.into(),
                ],
                output: PathBuf::new(),
                telemetry: false,
            })
            .unwrap();
        let ready = wait_for_snapshot(&supervisor, &ready_subscription, |snapshot| {
            snapshot.stderr.contains(READY_MARKER)
        })
        .await;
        assert_eq!(ready.phase, crate::process_supervisor::Phase::Running);
        cx.run_until_parked();
        assert!(ready_updates.load(Ordering::Relaxed) > 0);
        let close_subscription = supervisor.subscribe();
        supervisor.stop();
        assert!(crate::wait_for_supervisor_terminal(&supervisor, &close_subscription).await);
        cx.run_until_parked();
        assert!(terminal_updates.load(Ordering::Relaxed) > 0);
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        drop(observation);
        drop(root);
    }
}
