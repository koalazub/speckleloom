use std::fmt::Write as _;
use std::sync::Arc;

use native_acquisition::{
    AcquisitionCore, AcquisitionFailure, AcquisitionFailureKind, BatchRouting,
    CameraConfigurationCallStatus, CameraConfigurationDecision, CameraConfigurationRuntime,
    CameraConfigurationSubmission, CameraConfigurationTicket, CameraDiscoveryError, CameraModelId,
    CameraOpenErrorKind, CameraOpenFailure, CameraProbeOutcome, CameraReconcileAction,
    CameraReconcileTrigger, CameraReconciler, CameraSerial, CameraSessionCore, CameraUsbSpeed,
    CapturedBatch, ChannelId, DerivedOutputFailure, DerivedOutputFailureKind,
    DeviceSensorConfiguration, EnumeratedCamera, FailureCategory, FrameImage,
    HotPixelBaselineStatus, HotPixelProfileState, HotPixelRecordingEvidence, HotPixelRuntime,
    LedgerSummary, McapStorageReceipt, MonoTime, PREVIEW_SLOT_BYTES_LIMIT, PiezoDrainOutcome,
    PreviewPipeline, PreviewRenderer, PreviewSettings, PreviewWorkerOutput,
    RECORDING_BATCH_HANDOFF_OVERHEAD, RERUN_QUEUE_BYTES_LIMIT, RawBlockReceipt,
    RawRecordingCompletion, RawStorageAbort, RawStorageReceipt, RawTrialPhase, RecordEpoch,
    RecordingQueueCore, RecordingQueueEntry, RecordingQueueLimits, RecordingStartFailureKind,
    RecordingStorage, RecordingStorageError, RecordingStorageHandle, RecordingStorageRequest,
    ReplaceLatestSlot, RerunCommand, RerunLifecycle, hot_pixel_report_packet,
    initial_state_from_sensor, recording_start_configuration, reopened_state_from_sensor,
};
use native_stream_types::{
    EVK4_HOT_PIXEL_PROFILE, NativeDeviceInfo, NativeDriverHealth, NativeEvent, NativeTrigger,
    PiezoBatch, PiezoSample, SensorGeometry,
};

use crate::clock::SimDuration;
use crate::kernel::{ActorId, WakeId, WakeReason};
use crate::plan::{AcquisitionFault, FaultSpec, FaultTarget};
use crate::rng::{DetRng, RngDomain, RngStream, SimSeed};
use crate::runner::{MAX_RUN_OUTPUT_BYTES, ScenarioContext, SimulationError, SimulationEvent};
use crate::scenarios::Simulation;
use crate::trace::{
    AcquisitionBatchOutcome, AcquisitionCameraAction, AcquisitionChannel, AcquisitionChannelHealth,
    AcquisitionConfigurationDecision, AcquisitionHotPixelStatus, AcquisitionPiezoOutcome,
    AcquisitionPreviewState, AcquisitionRecordingState, AcquisitionRerunState,
    AcquisitionStartFailure, AcquisitionTraceEvent, TraceEventKind,
};

const ACQUISITION_ACTOR: ActorId = ActorId::new(501);
const PREVIEW_ACTOR: ActorId = ActorId::new(502);
const PROVIDER: &str = "prophesee";
const CAMERA_SERIAL: &str = "EVK4-SIM-0001";
const SESSION_GENERATION: u64 = 7;
const REOPENED_GENERATION: u64 = 8;
const SENSOR_WIDTH: u32 = 1280;
const SENSOR_HEIGHT: u32 = 720;
const FRAME_WIDTH: u32 = 64;
const FRAME_HEIGHT: u32 = 48;
const TARGET_FPS: u16 = 120;
const ACCUMULATION_MS: u32 = 50;
const FINAL_STEP_ORDINAL: u32 = 9;
const EPOCH_UNIX_BASE_NS: u64 = 1_700_000_000_000_000_000;

fn emit(
    context: &mut ScenarioContext<'_>,
    event: AcquisitionTraceEvent,
) -> Result<(), SimulationError> {
    context.record_event(TraceEventKind::Acquisition {
        actor: ACQUISITION_ACTOR,
        event,
    })
}

fn enumerated_camera() -> EnumeratedCamera {
    EnumeratedCamera {
        model: CameraModelId::new("prophesee_evk4"),
        display_name: "EVK4 Synthetic".to_owned(),
        serial: CameraSerial::Known(CAMERA_SERIAL.to_owned()),
        bus_number: 1,
        address: 2,
        speed: CameraUsbSpeed::Super,
    }
}

fn device_info() -> NativeDeviceInfo {
    NativeDeviceInfo {
        name: "EVK4 Synthetic".to_owned(),
        serial: CAMERA_SERIAL.to_owned(),
        width: SENSOR_WIDTH,
        height: SENSOR_HEIGHT,
    }
}

fn interval_ns_for_fps(target_fps: u16) -> u64 {
    let fps = f64::from(target_fps.max(1));
    let nanos = (1_000_000_000.0 / fps).round();
    if nanos.is_finite() && nanos >= 0.0 && nanos <= u64::MAX as f64 {
        nanos as u64
    } else {
        u64::MAX
    }
}

fn channel_trace(channel: ChannelId) -> AcquisitionChannel {
    match channel {
        ChannelId::RawEvidence => AcquisitionChannel::RawEvidence,
        ChannelId::DerivedMcap => AcquisitionChannel::DerivedMcap,
        ChannelId::PiezoSpool => AcquisitionChannel::PiezoSpool,
        ChannelId::Preview => AcquisitionChannel::Preview,
        ChannelId::Rerun => AcquisitionChannel::Rerun,
        ChannelId::Diagnostics => AcquisitionChannel::Diagnostics,
        ChannelId::Output => AcquisitionChannel::Output,
        ChannelId::PiezoInput => AcquisitionChannel::PiezoInput,
    }
}

fn raw_phase_name(phase: RawTrialPhase) -> &'static str {
    match phase {
        RawTrialPhase::Absent => "absent",
        RawTrialPhase::Active => "active",
        RawTrialPhase::Complete => "complete",
        RawTrialPhase::Incomplete => "incomplete",
    }
}

fn recording_lifecycle_name(lifecycle: native_acquisition::RecordingLifecycle) -> &'static str {
    match lifecycle {
        native_acquisition::RecordingLifecycle::Idle => "idle",
        native_acquisition::RecordingLifecycle::Starting => "starting",
        native_acquisition::RecordingLifecycle::Recording => "recording",
        native_acquisition::RecordingLifecycle::Flushing => "flushing",
        native_acquisition::RecordingLifecycle::Completed => "completed",
        native_acquisition::RecordingLifecycle::Failed { .. } => "failed",
    }
}

struct SimPreviewRenderer {
    fail_next_update: bool,
}

impl SimPreviewRenderer {
    fn new() -> Self {
        Self {
            fail_next_update: false,
        }
    }
}

impl PreviewRenderer for SimPreviewRenderer {
    fn configure(
        &mut self,
        geometry: SensorGeometry,
        accumulation_ms: u32,
    ) -> Result<(), native_acquisition::PreviewFailure> {
        let _ = (geometry, accumulation_ms);
        Ok(())
    }

    fn reset(&mut self) -> Result<(), native_acquisition::PreviewFailure> {
        Ok(())
    }

    fn update(
        &mut self,
        batch: &CapturedBatch,
        _now: MonoTime,
    ) -> Result<(), native_acquisition::PreviewFailure> {
        let _ = batch;
        if self.fail_next_update {
            self.fail_next_update = false;
            return Err(native_acquisition::PreviewFailure::new(
                native_acquisition::PreviewFailureKind::Update,
                "simulated preview renderer failure",
            ));
        }
        Ok(())
    }

    fn render(
        &mut self,
        sequence: u64,
        sensor_clock_us: u64,
    ) -> Result<FrameImage, native_acquisition::PreviewFailure> {
        let pixel = (sequence % 3) as u8;
        let pixels = vec![pixel; (FRAME_WIDTH * FRAME_HEIGHT) as usize];
        Ok(FrameImage {
            width: FRAME_WIDTH,
            height: FRAME_HEIGHT,
            sensor_width: SENSOR_WIDTH,
            sensor_height: SENSOR_HEIGHT,
            sensor_clock_us,
            pixels,
        })
    }
}

struct SimStorage {
    next_handle: u64,
    fail_create_once: bool,
    fail_raw_finish_once: bool,
    fail_derived_submit_once: bool,
    fail_piezo_spool_once: bool,
    fail_mcap_finish_once: bool,
    raw_blocks_admitted: u64,
    raw_blocks_written: u64,
    raw_bytes_written: u64,
    mcap_events: u64,
    mcap_triggers: u64,
    mcap_piezo: u64,
    mcap_bytes: u64,
    spool_samples: u64,
}

impl SimStorage {
    fn new() -> Self {
        Self {
            next_handle: 1,
            fail_create_once: false,
            fail_raw_finish_once: false,
            fail_derived_submit_once: false,
            fail_piezo_spool_once: false,
            fail_mcap_finish_once: false,
            raw_blocks_admitted: 0,
            raw_blocks_written: 0,
            raw_bytes_written: 0,
            mcap_events: 0,
            mcap_triggers: 0,
            mcap_piezo: 0,
            mcap_bytes: 0,
            spool_samples: 0,
        }
    }
}

impl RecordingStorage for SimStorage {
    fn create_recording(
        &mut self,
        request: &RecordingStorageRequest,
    ) -> Result<RecordingStorageHandle, RecordingStorageError> {
        let _ = request;
        if self.fail_create_once {
            self.fail_create_once = false;
            return Err(RecordingStorageError::new(
                "create_recording",
                "simulated storage start failure",
            ));
        }
        let handle = RecordingStorageHandle::new(self.next_handle);
        self.next_handle = self.next_handle.saturating_add(1);
        Ok(handle)
    }

    fn admit_raw_block(
        &mut self,
        _handle: RecordingStorageHandle,
        _receipt: RawBlockReceipt,
        bytes: &[u8],
    ) -> Result<(), RecordingStorageError> {
        self.raw_blocks_admitted = self.raw_blocks_admitted.saturating_add(1);
        self.raw_blocks_written = self.raw_blocks_written.saturating_add(1);
        self.raw_bytes_written = self.raw_bytes_written.saturating_add(bytes.len() as u64);
        Ok(())
    }

    fn finish_raw(
        &mut self,
        _handle: RecordingStorageHandle,
        abort: Option<RawStorageAbort>,
        _completed_unix_ns: u64,
    ) -> RawStorageReceipt {
        let failed = self.fail_raw_finish_once || abort.is_some();
        self.fail_raw_finish_once = false;
        if failed {
            RawStorageReceipt {
                complete: false,
                blocks_admitted: self.raw_blocks_admitted,
                blocks_written: self.raw_blocks_written,
                bytes_written: self.raw_bytes_written,
                failure: Some("simulated raw sink finalization failure".to_owned()),
            }
        } else {
            RawStorageReceipt {
                complete: true,
                blocks_admitted: self.raw_blocks_admitted,
                blocks_written: self.raw_blocks_written,
                bytes_written: self.raw_bytes_written,
                failure: None,
            }
        }
    }

    fn submit_mcap_batch(
        &mut self,
        _handle: RecordingStorageHandle,
        batch: &CapturedBatch,
        _log_time_unix_ns: u64,
    ) -> Result<(), RecordingStorageError> {
        if self.fail_derived_submit_once {
            self.fail_derived_submit_once = false;
            return Err(RecordingStorageError::new(
                "submit_mcap_batch",
                "simulated derived MCAP submit failure",
            ));
        }
        self.mcap_events = self.mcap_events.saturating_add(batch.events.len() as u64);
        self.mcap_triggers = self
            .mcap_triggers
            .saturating_add(batch.triggers.len() as u64);
        self.mcap_bytes = self
            .mcap_bytes
            .saturating_add(64)
            .saturating_add((batch.events.len() as u64).saturating_mul(8))
            .saturating_add((batch.triggers.len() as u64).saturating_mul(4));
        Ok(())
    }

    fn submit_mcap_piezo(
        &mut self,
        _handle: RecordingStorageHandle,
        batch: &PiezoBatch,
        _log_time_unix_ns: u64,
    ) -> Result<(), RecordingStorageError> {
        self.mcap_piezo = self.mcap_piezo.saturating_add(batch.samples.len() as u64);
        self.mcap_bytes = self
            .mcap_bytes
            .saturating_add(32)
            .saturating_add((batch.samples.len() as u64).saturating_mul(8));
        Ok(())
    }

    fn mark_mcap_incomplete(&mut self, _handle: RecordingStorageHandle, _reason: &str) {}

    fn abandon_mcap(
        &mut self,
        _handle: RecordingStorageHandle,
        _reason: &str,
    ) -> Result<(), RecordingStorageError> {
        Ok(())
    }

    fn finish_mcap(
        &mut self,
        _handle: RecordingStorageHandle,
        _completed_unix_ns: u64,
    ) -> Result<McapStorageReceipt, RecordingStorageError> {
        if self.fail_mcap_finish_once {
            self.fail_mcap_finish_once = false;
            return Err(RecordingStorageError::new(
                "finish_mcap",
                "simulated derived MCAP finalization failure",
            ));
        }
        Ok(McapStorageReceipt {
            events_written: self.mcap_events,
            triggers_written: self.mcap_triggers,
            piezo_samples_written: self.mcap_piezo,
            bytes_written: self.mcap_bytes,
        })
    }

    fn open_piezo_spool(
        &mut self,
        _handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError> {
        Ok(())
    }

    fn append_piezo_spool(
        &mut self,
        _handle: RecordingStorageHandle,
        batch: &PiezoBatch,
    ) -> Result<(), RecordingStorageError> {
        if self.fail_piezo_spool_once {
            self.fail_piezo_spool_once = false;
            return Err(RecordingStorageError::new(
                "append_piezo_spool",
                "simulated piezo spool write failure",
            ));
        }
        self.spool_samples = self
            .spool_samples
            .saturating_add(batch.samples.len() as u64);
        Ok(())
    }

    fn finish_piezo_spool(
        &mut self,
        _handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError> {
        Ok(())
    }

    fn preserve_piezo_spool(&mut self, _handle: RecordingStorageHandle) {}

    fn discard_piezo_spool(&mut self, _handle: RecordingStorageHandle) {}

    fn derive_mcap_from_raw(
        &mut self,
        _handle: RecordingStorageHandle,
        _completed_unix_ns: u64,
    ) -> Result<McapStorageReceipt, RecordingStorageError> {
        Ok(McapStorageReceipt {
            events_written: self.mcap_events,
            triggers_written: self.mcap_triggers,
            piezo_samples_written: self.mcap_piezo,
            bytes_written: self.mcap_bytes,
        })
    }

    fn remove_piezo_spool(&mut self, _recording_path: &str) {}

    fn discard_incomplete_output(
        &mut self,
        _recording_path: &str,
    ) -> Result<(), RecordingStorageError> {
        Ok(())
    }

    fn artifact_bytes(&self, _handle: RecordingStorageHandle) -> Option<Vec<u8>> {
        None
    }
}

pub(crate) struct AcquisitionSimulation {
    seed: SimSeed,
    rng_camera: DetRng,
    rng_preview: DetRng,
    rng_data: DetRng,
    rng_piezo: DetRng,
    next_ordinal: u32,
    pending_main: Option<WakeId>,
    pending_preview: Option<WakeId>,
    complete: bool,
    reconciler: CameraReconciler,
    camera: CameraSessionCore,
    camera_open: bool,
    camera_opens: u64,
    camera_reconnects: u64,
    camera_retries: u64,
    retry_wait: bool,
    config: CameraConfigurationRuntime,
    config_readbacks: u64,
    session_reopens: u64,
    core: Option<AcquisitionCore>,
    preview: Option<PreviewPipeline<SimPreviewRenderer>>,
    storage: SimStorage,
    storage_handle: Option<RecordingStorageHandle>,
    epoch: Option<RecordEpoch>,
    epoch_sequence: u64,
    next_sensor_clock_us: u64,
    next_piezo_us: u64,
    start_rejections: u64,
    clock_regressions: u64,
    invalid_batches: u64,
    decode_errors: u64,
    protocol_overflows: u64,
    hot_pixel_candidates: u32,
    hot_pixel_packet_bytes: usize,
    preview_frames: u64,
    preview_failures_recovered: u64,
    rerun_failures_recovered: u64,
    faults_applied: u64,
    faults_observed: u64,
    raw_failed: bool,
    derived_failed: bool,
    piezo_spool_failed: bool,
    raw_blocks_final_written: u64,
    raw_bytes_final_written: u64,
    raw_complete: bool,
    derived_complete: bool,
    summary: Option<LedgerSummary>,
    failed_channels: u64,
    queue_overflow_aborts: u64,
    shutdown_done: bool,
}

impl AcquisitionSimulation {
    pub(crate) fn new(seed: SimSeed) -> Self {
        let rng_camera = RngStream::new(seed, RngDomain::Camera, ACQUISITION_ACTOR, 0).generator();
        let rng_preview = RngStream::new(seed, RngDomain::Preview, PREVIEW_ACTOR, 0).generator();
        let rng_data = RngStream::new(seed, RngDomain::Transport, ACQUISITION_ACTOR, 0).generator();
        let rng_piezo = RngStream::new(seed, RngDomain::Piezo, ACQUISITION_ACTOR, 0).generator();
        Self {
            seed,
            rng_camera,
            rng_preview,
            rng_data,
            rng_piezo,
            next_ordinal: 1,
            pending_main: None,
            pending_preview: None,
            complete: false,
            reconciler: CameraReconciler::new(),
            camera: CameraSessionCore::new(),
            camera_open: false,
            camera_opens: 0,
            camera_reconnects: 0,
            camera_retries: 0,
            retry_wait: false,
            config: CameraConfigurationRuntime::new(),
            config_readbacks: 0,
            session_reopens: 0,
            core: None,
            preview: None,
            storage: SimStorage::new(),
            storage_handle: None,
            epoch: None,
            epoch_sequence: 0,
            next_sensor_clock_us: 0,
            next_piezo_us: 0,
            start_rejections: 0,
            clock_regressions: 0,
            invalid_batches: 0,
            decode_errors: 0,
            protocol_overflows: 0,
            hot_pixel_candidates: 0,
            hot_pixel_packet_bytes: 0,
            preview_frames: 0,
            preview_failures_recovered: 0,
            rerun_failures_recovered: 0,
            faults_applied: 0,
            faults_observed: 0,
            raw_failed: false,
            derived_failed: false,
            piezo_spool_failed: false,
            raw_blocks_final_written: 0,
            raw_bytes_final_written: 0,
            raw_complete: false,
            derived_complete: false,
            summary: None,
            failed_channels: 0,
            queue_overflow_aborts: 0,
            shutdown_done: false,
        }
    }

    fn take_fault(
        &mut self,
        context: &mut ScenarioContext<'_>,
        ordinal: u32,
    ) -> Result<Option<AcquisitionFault>, SimulationError> {
        match context.take_fault(FaultTarget::Acquisition { ordinal })? {
            None => Ok(None),
            Some(FaultSpec::Acquisition { fault, .. }) => {
                self.faults_applied = self.faults_applied.saturating_add(1);
                Ok(Some(fault))
            }
            Some(_) => Err(SimulationError::InvalidFault { index: ordinal }),
        }
    }

    fn observe_fault(
        &mut self,
        context: &mut ScenarioContext<'_>,
        fault: AcquisitionFault,
        recovered: bool,
    ) -> Result<(), SimulationError> {
        self.faults_observed = self.faults_observed.saturating_add(1);
        emit(context, AcquisitionTraceEvent::Fault { fault, recovered })
    }

    fn step_delay_ns(&mut self, ordinal: u32) -> u64 {
        match ordinal {
            1 => 300_000 + self.rng_camera.below(200_001),
            2 => {
                if self.retry_wait {
                    120_000_000 + self.rng_camera.below(5_000_001)
                } else {
                    250_000 + self.rng_camera.below(100_001)
                }
            }
            3 => 200_000 + self.rng_camera.below(100_001),
            4 => 300_000 + self.rng_preview.below(200_001),
            5 => 4_200_000 + self.rng_preview.below(300_001),
            6 => 4_200_000 + self.rng_preview.below(300_001),
            7 => 4_200_000 + self.rng_preview.below(300_001),
            8 => 300_000 + self.rng_preview.below(100_001),
            9 => 200_000 + self.rng_preview.below(100_001),
            _ => 100_000,
        }
    }

    fn schedule_main(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let ordinal = self.next_ordinal;
        let delay = self.step_delay_ns(ordinal);
        let wake_at = context.wake_at_after(SimDuration::from_nanoseconds(delay))?;
        let wake_id =
            context.schedule_wake(ACQUISITION_ACTOR, wake_at, WakeReason::AcquisitionStep)?;
        self.pending_main = Some(wake_id);
        Ok(())
    }

    fn cancel_preview_wake(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        if let Some(wake_id) = self.pending_preview.take() {
            let _ = context.cancel_wake(wake_id)?;
        }
        Ok(())
    }

    fn schedule_preview_wake(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        if self.complete || self.pending_preview.is_some() {
            return Ok(());
        }
        let Some(preview) = self.preview.as_ref() else {
            return Ok(());
        };
        let Some(deadline) = preview.worker_deadline() else {
            return Ok(());
        };
        let now_ns = context.now().nanoseconds();
        let deadline_ns = deadline.nanoseconds().max(now_ns);
        let delay = SimDuration::from_nanoseconds(deadline_ns.saturating_sub(now_ns));
        let wake_at = context.wake_at_after(delay)?;
        let wake_id = context.schedule_wake(PREVIEW_ACTOR, wake_at, WakeReason::PreviewCadence)?;
        self.pending_preview = Some(wake_id);
        Ok(())
    }

    fn pending_camera_generation(&self) -> u64 {
        self.reconciler
            .pending_probe()
            .map_or(0, |generation| generation.sequence())
    }

    fn emit_reconcile_action(
        &mut self,
        context: &mut ScenarioContext<'_>,
        action: &CameraReconcileAction,
    ) -> Result<(), SimulationError> {
        match action {
            CameraReconcileAction::Enumerate { generation } => {
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::Enumerate,
                        generation: generation.sequence(),
                        devices: 0,
                        attempt: 0,
                    },
                )?;
            }
            CameraReconcileAction::Open { generation, .. } => {
                let sequence = generation.sequence();
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::Opening,
                        generation: sequence,
                        devices: 1,
                        attempt: 1,
                    },
                )?;
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::Opened,
                        generation: sequence,
                        devices: 1,
                        attempt: 1,
                    },
                )?;
            }
            CameraReconcileAction::RetryScheduled {
                generation,
                attempt,
                ..
            } => {
                self.retry_wait = true;
                self.camera_retries = self.camera_retries.saturating_add(1);
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::RetryScheduled,
                        generation: generation.sequence(),
                        devices: 1,
                        attempt: *attempt,
                    },
                )?;
            }
            CameraReconcileAction::FailClosed { generation, .. } => {
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::FailedClosed,
                        generation: generation.sequence(),
                        devices: 0,
                        attempt: 1,
                    },
                )?;
            }
            CameraReconcileAction::ResolveAmbiguity { .. }
            | CameraReconcileAction::CloseCurrent { .. }
            | CameraReconcileAction::Noop => {}
        }
        Ok(())
    }

    fn trigger_reconcile(
        &mut self,
        context: &mut ScenarioContext<'_>,
        trigger: CameraReconcileTrigger,
        now_ns: u64,
    ) -> Result<(), SimulationError> {
        let action = self
            .reconciler
            .trigger(trigger, MonoTime::from_nanoseconds(now_ns));
        self.emit_reconcile_action(context, &action)
    }

    fn finish_probe(
        &mut self,
        context: &mut ScenarioContext<'_>,
        outcome: CameraProbeOutcome,
        now_ns: u64,
    ) -> Result<(), SimulationError> {
        let Some(generation) = self.reconciler.pending_probe() else {
            return Ok(());
        };
        let action = self.reconciler.complete_probe(
            generation,
            outcome,
            MonoTime::from_nanoseconds(now_ns),
            PROVIDER,
        );
        self.emit_reconcile_action(context, &action)
    }

    fn open_camera_session(&mut self) {
        self.camera.begin_open(Some(CAMERA_SERIAL.to_owned()));
        self.camera.open_succeeded(
            device_info(),
            CameraModelId::new("prophesee_evk4"),
            SESSION_GENERATION,
        );
        self.camera_open = true;
        self.camera_opens = self.camera_opens.saturating_add(1);
    }

    fn reopen_camera_session(&mut self) -> Result<(), SimulationError> {
        let (_serial, model) = self
            .camera
            .begin_reopen()
            .ok()
            .ok_or(SimulationError::Invariant { code: 120 })?;
        self.camera
            .reopen_succeeded(device_info(), model)
            .ok()
            .ok_or(SimulationError::Invariant { code: 121 })?;
        self.camera_open = true;
        Ok(())
    }

    fn advance_sensor_clock(&mut self) -> u64 {
        let jitter = self.rng_data.below(200);
        let base = self.next_sensor_clock_us.max(5_000);
        let next = base.saturating_add(1_000).saturating_add(jitter);
        self.next_sensor_clock_us = next;
        next
    }

    fn build_batch(
        &mut self,
        sensor_clock_us: u64,
        event_count: usize,
        hot_pixel_events: usize,
    ) -> Arc<CapturedBatch> {
        let base_t = sensor_clock_us.saturating_sub(event_count as u64);
        let mut events = Vec::with_capacity(event_count);
        for index in 0..event_count {
            let (x, y, on) = if index < hot_pixel_events {
                (9, 9, true)
            } else {
                let x = self.rng_data.below(u64::from(SENSOR_WIDTH)) as u16;
                let y = self.rng_data.below(u64::from(SENSOR_HEIGHT)) as u16;
                let on = self.rng_data.next_bool();
                (x, y, on)
            };
            events.push(NativeEvent {
                t_us: base_t.saturating_add(index as u64),
                x,
                y,
                on,
            });
        }
        let trigger_id = (self.rng_data.below(4) as u8) + 1;
        let triggers = vec![NativeTrigger {
            t_us: sensor_clock_us,
            id: trigger_id,
            rising: true,
        }];
        let health = if self.rng_data.next_bool() {
            Some(NativeDriverHealth {
                backlog_packets: self.rng_data.below(4),
                dropped_packets: Some(0),
                delivery_latency_ms: 0.25 + (self.rng_data.below(4) as f64) * 0.25,
            })
        } else {
            None
        };
        Arc::new(CapturedBatch {
            events,
            triggers,
            sensor_clock_us,
            received_monotonic_ns: sensor_clock_us.saturating_mul(1_000),
            health,
        })
    }

    fn emit_queue_bounds(&self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let Some(core) = self.core.as_ref() else {
            return Ok(());
        };
        core.queue()
            .verify_invariants()
            .ok()
            .ok_or(SimulationError::Invariant { code: 21 })?;
        let limits = core.queue().limits();
        let count_limit = limits.max_items as u64;
        let count = core.queue().len() as u64;
        let pending = core.queue().queued_bytes() as u64;
        let byte_limit = limits.pending_bytes as u64;
        let raw_piezo = core.queue().raw_piezo_queued_bytes() as u64;
        let raw_limit = limits.raw_piezo_bytes as u64;
        emit(
            context,
            AcquisitionTraceEvent::Bounds {
                channel: AcquisitionChannel::DerivedMcap,
                bytes: pending,
                byte_limit,
                count,
                count_limit,
            },
        )?;
        emit(
            context,
            AcquisitionTraceEvent::Bounds {
                channel: AcquisitionChannel::PiezoSpool,
                bytes: raw_piezo,
                byte_limit: raw_limit,
                count: 0,
                count_limit,
            },
        )?;
        Ok(())
    }

    fn emit_preview_snapshot(
        &self,
        context: &mut ScenarioContext<'_>,
        state: AcquisitionPreviewState,
        overrides: Option<(u64, u64, u64, bool)>,
    ) -> Result<(), SimulationError> {
        let Some(preview) = self.preview.as_ref() else {
            return Ok(());
        };
        let stats = preview.stats();
        let counters = preview.slot().counters();
        let interval_ns = preview.current_settings().map_or_else(
            || interval_ns_for_fps(TARGET_FPS),
            |settings| interval_ns_for_fps(settings.target_fps),
        );
        let (sequence, interval, skipped, immediate) =
            overrides.unwrap_or((stats.sequence, interval_ns, stats.skipped_batches, false));
        let pending_bytes = counters.pending_bytes as u64;
        emit(
            context,
            AcquisitionTraceEvent::Preview {
                state,
                sequence,
                interval_ns: interval,
                skipped_batches: skipped,
                pending_bytes,
                pending_limit: PREVIEW_SLOT_BYTES_LIMIT as u64,
                immediate,
            },
        )?;
        emit(
            context,
            AcquisitionTraceEvent::Bounds {
                channel: AcquisitionChannel::Preview,
                bytes: pending_bytes,
                byte_limit: PREVIEW_SLOT_BYTES_LIMIT as u64,
                count: counters.pending_items as u64,
                count_limit: 1,
            },
        )?;
        Ok(())
    }

    fn emit_rerun_snapshot(
        &self,
        context: &mut ScenarioContext<'_>,
        state_override: Option<AcquisitionRerunState>,
    ) -> Result<(), SimulationError> {
        let Some(core) = self.core.as_ref() else {
            return Ok(());
        };
        let lifecycle = core.rerun().lifecycle();
        if state_override.is_none() && lifecycle == RerunLifecycle::Disabled {
            return Ok(());
        }
        let state = state_override.unwrap_or(match lifecycle {
            RerunLifecycle::Disabled => AcquisitionRerunState::Disabled,
            RerunLifecycle::Connecting => AcquisitionRerunState::Connecting,
            RerunLifecycle::Connected => AcquisitionRerunState::Connected,
            RerunLifecycle::Failed => AcquisitionRerunState::Failed,
        });
        let sampled = core.rerun().sampled_events();
        let skipped = core.rerun().skipped_batches();
        let queue_bytes = core.rerun().queue_bytes() as u64;
        let queue_limit = RERUN_QUEUE_BYTES_LIMIT as u64;
        emit(
            context,
            AcquisitionTraceEvent::Rerun {
                state,
                sampled_events: sampled,
                skipped_batches: skipped,
                queue_bytes,
                queue_limit,
            },
        )?;
        emit(
            context,
            AcquisitionTraceEvent::Bounds {
                channel: AcquisitionChannel::Rerun,
                bytes: queue_bytes,
                byte_limit: queue_limit,
                count: 0,
                count_limit: u64::MAX,
            },
        )?;
        Ok(())
    }

    fn route_batch(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        batch: Arc<CapturedBatch>,
        membership: Option<RecordEpoch>,
    ) -> Result<(), SimulationError> {
        let now = MonoTime::from_nanoseconds(now_ns);
        let routing = {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            core.route_batch(Arc::clone(&batch), membership, now)
        };
        let outcome = match routing {
            BatchRouting::Accepted {
                queued_for_recording,
                diagnostics_requested,
                preview_routed,
                ..
            } => AcquisitionBatchOutcome::Accepted {
                recorded: queued_for_recording,
                preview_routed,
                diagnostics: diagnostics_requested,
            },
            BatchRouting::RejectedClockRegression { .. } => {
                AcquisitionBatchOutcome::RejectedClockRegression
            }
            BatchRouting::RejectedInvalidBatch => AcquisitionBatchOutcome::RejectedInvalid,
        };
        let sensor_clock_us = batch.sensor_clock_us;
        let events = batch.events.len() as u64;
        let triggers = batch.triggers.len() as u64;
        emit(
            context,
            AcquisitionTraceEvent::Batch {
                sensor_clock_us,
                events,
                triggers,
                outcome,
            },
        )?;
        match outcome {
            AcquisitionBatchOutcome::Accepted { preview_routed, .. } => {
                if sensor_clock_us > self.next_sensor_clock_us {
                    self.next_sensor_clock_us = sensor_clock_us;
                }
                if preview_routed {
                    let now = MonoTime::from_nanoseconds(now_ns);
                    if let Some(preview) = self.preview.as_mut() {
                        let _ = preview.submit_batch(Arc::clone(&batch), now);
                    }
                }
            }
            AcquisitionBatchOutcome::RejectedClockRegression => {
                self.clock_regressions = self.clock_regressions.saturating_add(1);
            }
            AcquisitionBatchOutcome::RejectedInvalid => {
                self.invalid_batches = self.invalid_batches.saturating_add(1);
            }
        }
        self.emit_queue_bounds(context)?;
        self.emit_rerun_snapshot(context, None)?;
        Ok(())
    }

    fn route_piezo_batch(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        membership: Option<RecordEpoch>,
        sample_count: usize,
    ) -> Result<(), SimulationError> {
        let start = self.next_piezo_us.saturating_add(100);
        self.next_piezo_us = start.saturating_add((sample_count as u64).saturating_mul(50));
        let mut samples = Vec::with_capacity(sample_count);
        for index in 0..sample_count {
            let raw = self.rng_piezo.below(4096) as u16;
            samples.push(PiezoSample {
                device_us: start.saturating_add((index as u64).saturating_mul(50)),
                raw,
                host_mono_ns: now_ns.saturating_add((index as u64).saturating_mul(1_000)),
            });
        }
        let batch = Arc::new(PiezoBatch { samples });
        let outcome = {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 22 });
            };
            core.route_piezo(
                Arc::clone(&batch),
                membership,
                MonoTime::from_nanoseconds(now_ns),
            )
        };
        let trace_outcome = match outcome {
            PiezoDrainOutcome::RawQueued { .. } => AcquisitionPiezoOutcome::RawQueued,
            PiezoDrainOutcome::DerivedQueued { .. } => AcquisitionPiezoOutcome::DerivedQueued,
            PiezoDrainOutcome::Ignored => AcquisitionPiezoOutcome::Ignored,
            PiezoDrainOutcome::RawQueueOverflow { .. } => AcquisitionPiezoOutcome::RawQueueOverflow,
            PiezoDrainOutcome::DerivedQueueOverflow => {
                AcquisitionPiezoOutcome::DerivedQueueOverflow
            }
        };
        emit(
            context,
            AcquisitionTraceEvent::Piezo {
                samples: sample_count as u64,
                outcome: trace_outcome,
            },
        )?;
        self.emit_queue_bounds(context)?;
        self.emit_rerun_snapshot(context, None)?;
        Ok(())
    }

    fn drain_recording(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
    ) -> Result<(), SimulationError> {
        let Some(handle) = self.storage_handle else {
            return Ok(());
        };
        let log_time_ns = EPOCH_UNIX_BASE_NS.saturating_add(now_ns);
        loop {
            let entry = {
                let Some(core) = self.core.as_mut() else {
                    return Err(SimulationError::Invariant { code: 20 });
                };
                core.queue_mut().pop()
            };
            let Some(entry) = entry else {
                break;
            };
            let payload_bytes = entry.payload_bytes();
            let active_epoch = {
                let Some(core) = self.core.as_ref() else {
                    return Err(SimulationError::Invariant { code: 20 });
                };
                core.runtime().active_raw_epoch()
            };
            match entry {
                RecordingQueueEntry::Start { .. } => {
                    let Some(core) = self.core.as_mut() else {
                        return Err(SimulationError::Invariant { code: 20 });
                    };
                    core.queue_mut().complete_start_operation(true);
                }
                RecordingQueueEntry::Batch(batch) => {
                    if let Some(epoch) = active_epoch {
                        let raw_bytes = (batch.events.len() as u64)
                            .saturating_mul(8)
                            .saturating_add((batch.triggers.len() as u64).saturating_mul(4))
                            .max(8) as usize;
                        let block_bytes = vec![0x5a_u8; raw_bytes];
                        let receipt = RawBlockReceipt {
                            unix_ns: log_time_ns,
                            monotonic_ns: now_ns,
                        };
                        match self.storage.admit_raw_block(handle, receipt, &block_bytes) {
                            Ok(()) => {
                                let Some(core) = self.core.as_mut() else {
                                    return Err(SimulationError::Invariant { code: 20 });
                                };
                                core.record_raw_block_admitted(epoch, block_bytes.len() as u64);
                                self.raw_blocks_final_written =
                                    self.raw_blocks_final_written.saturating_add(1);
                                self.raw_bytes_final_written = self
                                    .raw_bytes_final_written
                                    .saturating_add(block_bytes.len() as u64);
                            }
                            Err(error) => {
                                if !self.raw_failed {
                                    self.raw_failed = true;
                                    let Some(core) = self.core.as_mut() else {
                                        return Err(SimulationError::Invariant { code: 20 });
                                    };
                                    core.channels_mut().latch_failure(
                                        ChannelId::RawEvidence,
                                        FailureCategory::RecordingRawFinalize,
                                        error.to_string(),
                                    );
                                    emit(
                                        context,
                                        AcquisitionTraceEvent::Channel {
                                            channel: AcquisitionChannel::RawEvidence,
                                            health: AcquisitionChannelHealth::Failed,
                                        },
                                    )?;
                                }
                            }
                        }
                    }
                    let derived_unavailable = self.derived_failed
                        || self
                            .core
                            .as_ref()
                            .is_some_and(|core| core.channels().is_failed(ChannelId::DerivedMcap));
                    if !derived_unavailable {
                        match self.storage.submit_mcap_batch(handle, &batch, log_time_ns) {
                            Ok(()) => {
                                if let Some(epoch) = active_epoch {
                                    let Some(core) = self.core.as_mut() else {
                                        return Err(SimulationError::Invariant { code: 20 });
                                    };
                                    core.ledger_mut().record_mcap(
                                        epoch,
                                        batch.events.len() as u64,
                                        batch.triggers.len() as u64,
                                        0,
                                    );
                                }
                            }
                            Err(error) => {
                                self.derived_failed = true;
                                let Some(core) = self.core.as_mut() else {
                                    return Err(SimulationError::Invariant { code: 20 });
                                };
                                core.note_derived_failure(DerivedOutputFailure::new(
                                    DerivedOutputFailureKind::Submit,
                                    error.to_string(),
                                ));
                                emit(
                                    context,
                                    AcquisitionTraceEvent::Channel {
                                        channel: AcquisitionChannel::DerivedMcap,
                                        health: AcquisitionChannelHealth::Failed,
                                    },
                                )?;
                            }
                        }
                    } else {
                        self.derived_failed = true;
                    }
                    let Some(core) = self.core.as_mut() else {
                        return Err(SimulationError::Invariant { code: 20 });
                    };
                    core.queue_mut().complete_batch_operation(payload_bytes);
                }
                RecordingQueueEntry::Piezo(batch) => {
                    let derived_unavailable = self.derived_failed
                        || self
                            .core
                            .as_ref()
                            .is_some_and(|core| core.channels().is_failed(ChannelId::DerivedMcap));
                    if !derived_unavailable {
                        match self.storage.submit_mcap_piezo(handle, &batch, log_time_ns) {
                            Ok(()) => {}
                            Err(error) => {
                                self.derived_failed = true;
                                let Some(core) = self.core.as_mut() else {
                                    return Err(SimulationError::Invariant { code: 20 });
                                };
                                core.note_derived_failure(DerivedOutputFailure::new(
                                    DerivedOutputFailureKind::Submit,
                                    error.to_string(),
                                ));
                                emit(
                                    context,
                                    AcquisitionTraceEvent::Channel {
                                        channel: AcquisitionChannel::DerivedMcap,
                                        health: AcquisitionChannelHealth::Failed,
                                    },
                                )?;
                            }
                        }
                    } else {
                        self.derived_failed = true;
                    }
                    let Some(core) = self.core.as_mut() else {
                        return Err(SimulationError::Invariant { code: 20 });
                    };
                    core.queue_mut().complete_batch_operation(payload_bytes);
                }
                RecordingQueueEntry::RawPiezo { epoch, batch } => {
                    let samples = batch.samples.len() as u64;
                    if let Err(error) = self.storage.append_piezo_spool(handle, &batch)
                        && !self.piezo_spool_failed
                    {
                        self.piezo_spool_failed = true;
                        let Some(core) = self.core.as_mut() else {
                            return Err(SimulationError::Invariant { code: 20 });
                        };
                        core.channels_mut().latch_failure(
                            ChannelId::PiezoSpool,
                            FailureCategory::PiezoSpool,
                            error.to_string(),
                        );
                        emit(
                            context,
                            AcquisitionTraceEvent::Channel {
                                channel: AcquisitionChannel::PiezoSpool,
                                health: AcquisitionChannelHealth::Failed,
                            },
                        )?;
                    }
                    let derived_unavailable = self.derived_failed
                        || self
                            .core
                            .as_ref()
                            .is_some_and(|core| core.channels().is_failed(ChannelId::DerivedMcap));
                    if !derived_unavailable {
                        match self.storage.submit_mcap_piezo(handle, &batch, log_time_ns) {
                            Ok(()) => {
                                let Some(core) = self.core.as_mut() else {
                                    return Err(SimulationError::Invariant { code: 20 });
                                };
                                core.ledger_mut().record_mcap(epoch, 0, 0, samples);
                            }
                            Err(error) => {
                                self.derived_failed = true;
                                let Some(core) = self.core.as_mut() else {
                                    return Err(SimulationError::Invariant { code: 20 });
                                };
                                core.note_derived_failure(DerivedOutputFailure::new(
                                    DerivedOutputFailureKind::Submit,
                                    error.to_string(),
                                ));
                                emit(
                                    context,
                                    AcquisitionTraceEvent::Channel {
                                        channel: AcquisitionChannel::DerivedMcap,
                                        health: AcquisitionChannelHealth::Failed,
                                    },
                                )?;
                            }
                        }
                    } else {
                        self.derived_failed = true;
                    }
                    let Some(core) = self.core.as_mut() else {
                        return Err(SimulationError::Invariant { code: 20 });
                    };
                    core.queue_mut().complete_raw_piezo_operation(payload_bytes);
                }
                RecordingQueueEntry::Stop
                | RecordingQueueEntry::Abort(_)
                | RecordingQueueEntry::Shutdown => {
                    let Some(core) = self.core.as_mut() else {
                        return Err(SimulationError::Invariant { code: 20 });
                    };
                    core.queue_mut().complete_control_operation();
                }
            }
        }
        self.emit_queue_bounds(context)?;
        Ok(())
    }

    fn handle_preview_output(
        &mut self,
        context: &mut ScenarioContext<'_>,
        output: PreviewWorkerOutput,
    ) -> Result<(), SimulationError> {
        match output {
            PreviewWorkerOutput::Idle | PreviewWorkerOutput::SettingsApplied { .. } => Ok(()),
            PreviewWorkerOutput::BatchApplied { .. } => {
                self.emit_preview_snapshot(context, AcquisitionPreviewState::Live, None)
            }
            PreviewWorkerOutput::Frame(frame) => {
                let sequence = frame.info.sequence;
                let interval_ns = frame.info.interval_ns;
                let skipped = frame.info.skipped_batches;
                let immediate = frame.info.immediate;
                let _ = frame.packet.len();
                self.preview_frames = self.preview_frames.saturating_add(1);
                self.emit_preview_snapshot(
                    context,
                    AcquisitionPreviewState::Frame,
                    Some((sequence, interval_ns, skipped, immediate)),
                )
            }
            PreviewWorkerOutput::Failed(failure) => {
                let message = failure.message.clone();
                let _category = failure.category();
                if let Some(core) = self.core.as_mut() {
                    core.note_preview_failure(message);
                }
                emit(
                    context,
                    AcquisitionTraceEvent::Channel {
                        channel: AcquisitionChannel::Preview,
                        health: AcquisitionChannelHealth::Failed,
                    },
                )?;
                self.emit_preview_snapshot(context, AcquisitionPreviewState::Failed, None)?;
                self.cancel_preview_wake(context)?;
                let settings = {
                    let Some(core) = self.core.as_ref() else {
                        return Err(SimulationError::Invariant { code: 30 });
                    };
                    core.preview_settings().clone()
                };
                let now = MonoTime::from_nanoseconds(context.now().nanoseconds());
                let Some(preview) = self.preview.as_mut() else {
                    return Err(SimulationError::Invariant { code: 30 });
                };
                preview
                    .recover(settings, now)
                    .ok()
                    .ok_or(SimulationError::Invariant { code: 31 })?;
                *preview.slot_mut() = ReplaceLatestSlot::new(PREVIEW_SLOT_BYTES_LIMIT);
                if let Some(core) = self.core.as_mut() {
                    core.channels_mut()
                        .reset_for_new_recording(ChannelId::Preview);
                }
                self.preview_failures_recovered = self.preview_failures_recovered.saturating_add(1);
                emit(
                    context,
                    AcquisitionTraceEvent::Channel {
                        channel: AcquisitionChannel::Preview,
                        health: AcquisitionChannelHealth::Healthy,
                    },
                )?;
                self.emit_preview_snapshot(context, AcquisitionPreviewState::Live, None)
            }
        }
    }

    fn pump_preview(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let has_work = self
            .preview
            .as_ref()
            .is_some_and(|preview| preview.has_worker_work());
        if !has_work {
            return self.schedule_preview_wake(context);
        }
        let now = MonoTime::from_nanoseconds(context.now().nanoseconds());
        let output = {
            let Some(preview) = self.preview.as_mut() else {
                return Ok(());
            };
            preview.worker_step(now)
        };
        self.handle_preview_output(context, output)?;
        self.schedule_preview_wake(context)
    }

    fn update_preview_settings(
        &mut self,
        context: &mut ScenarioContext<'_>,
        paused: bool,
    ) -> Result<(), SimulationError> {
        let settings = {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 32 });
            };
            core.set_preview_paused(paused);
            core.preview_settings().clone()
        };
        let now = MonoTime::from_nanoseconds(context.now().nanoseconds());
        let output = {
            let Some(preview) = self.preview.as_mut() else {
                return Err(SimulationError::Invariant { code: 32 });
            };
            preview
                .update_settings(settings, now)
                .ok()
                .ok_or(SimulationError::Invariant { code: 33 })?
        };
        if matches!(output, PreviewWorkerOutput::Failed(_)) {
            return Err(SimulationError::Invariant { code: 34 });
        }
        let state = if paused {
            AcquisitionPreviewState::Paused
        } else {
            AcquisitionPreviewState::Live
        };
        self.emit_preview_snapshot(context, state, None)?;
        if paused {
            self.cancel_preview_wake(context)?;
        }
        Ok(())
    }

    fn step_camera_setup(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        fault: Option<AcquisitionFault>,
    ) -> Result<(), SimulationError> {
        let now = MonoTime::from_nanoseconds(now_ns);
        let startup = self
            .reconciler
            .trigger(CameraReconcileTrigger::Startup, now);
        let startup_generation = match &startup {
            CameraReconcileAction::Enumerate { generation } => generation.sequence(),
            _ => 0,
        };
        self.emit_reconcile_action(context, &startup)?;
        self.finish_probe(context, CameraProbeOutcome::Enumerated(Vec::new()), now_ns)?;
        emit(
            context,
            AcquisitionTraceEvent::Camera {
                action: AcquisitionCameraAction::WaitingForDevice,
                generation: startup_generation,
                devices: 0,
                attempt: 0,
            },
        )?;
        self.trigger_reconcile(context, CameraReconcileTrigger::HotplugAttach, now_ns)?;
        match fault {
            Some(AcquisitionFault::UsbBusy) => {
                let camera = enumerated_camera();
                self.finish_probe(
                    context,
                    CameraProbeOutcome::OpenFailed {
                        identity: camera.identity(PROVIDER),
                        failure: CameraOpenFailure::new(
                            CameraOpenErrorKind::Busy,
                            "simulated camera busy",
                        ),
                    },
                    now_ns,
                )?;
            }
            Some(AcquisitionFault::EnumerationFailed) => {
                self.finish_probe(
                    context,
                    CameraProbeOutcome::EnumerationFailed(CameraDiscoveryError::Usb(
                        "simulated USB enumeration failure".to_owned(),
                    )),
                    now_ns,
                )?;
                self.trigger_reconcile(context, CameraReconcileTrigger::HotplugAttach, now_ns)?;
                let camera = enumerated_camera();
                self.finish_probe(
                    context,
                    CameraProbeOutcome::Enumerated(vec![camera]),
                    now_ns,
                )?;
                self.open_camera_session();
                self.observe_fault(context, AcquisitionFault::EnumerationFailed, true)?;
            }
            Some(AcquisitionFault::HotplugDisconnect) => {
                let camera = enumerated_camera();
                self.finish_probe(
                    context,
                    CameraProbeOutcome::Enumerated(vec![camera]),
                    now_ns,
                )?;
                self.open_camera_session();
                self.trigger_reconcile(context, CameraReconcileTrigger::HotplugDetach, now_ns)?;
                let detached_generation = self.pending_camera_generation();
                self.finish_probe(context, CameraProbeOutcome::Enumerated(Vec::new()), now_ns)?;
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::HotplugDetached,
                        generation: detached_generation,
                        devices: 0,
                        attempt: 0,
                    },
                )?;
                self.camera.close();
                self.camera_open = false;
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::SessionClosed,
                        generation: detached_generation,
                        devices: 0,
                        attempt: 0,
                    },
                )?;
                self.trigger_reconcile(context, CameraReconcileTrigger::HotplugAttach, now_ns)?;
                let camera = enumerated_camera();
                self.finish_probe(
                    context,
                    CameraProbeOutcome::Enumerated(vec![camera]),
                    now_ns,
                )?;
                self.open_camera_session();
                self.camera_reconnects = self.camera_reconnects.saturating_add(1);
                self.observe_fault(context, AcquisitionFault::HotplugDisconnect, true)?;
            }
            _ => {
                let camera = enumerated_camera();
                self.finish_probe(
                    context,
                    CameraProbeOutcome::Enumerated(vec![camera]),
                    now_ns,
                )?;
                self.open_camera_session();
                self.trigger_reconcile(context, CameraReconcileTrigger::HotplugDetach, now_ns)?;
                let detached_generation = self.pending_camera_generation();
                self.finish_probe(context, CameraProbeOutcome::Enumerated(Vec::new()), now_ns)?;
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::HotplugDetached,
                        generation: detached_generation,
                        devices: 0,
                        attempt: 0,
                    },
                )?;
                self.camera.close();
                self.camera_open = false;
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::SessionClosed,
                        generation: detached_generation,
                        devices: 0,
                        attempt: 0,
                    },
                )?;
            }
        }
        Ok(())
    }

    fn step_camera_reconnect_and_config(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        fault: Option<AcquisitionFault>,
    ) -> Result<(), SimulationError> {
        if self.retry_wait {
            self.retry_wait = false;
            self.trigger_reconcile(context, CameraReconcileTrigger::RetryDeadline, now_ns)?;
            let generation = self.pending_camera_generation();
            let camera = enumerated_camera();
            self.finish_probe(
                context,
                CameraProbeOutcome::Enumerated(vec![camera]),
                now_ns,
            )?;
            self.open_camera_session();
            emit(
                context,
                AcquisitionTraceEvent::Camera {
                    action: AcquisitionCameraAction::RetryRecovered,
                    generation,
                    devices: 1,
                    attempt: 2,
                },
            )?;
            self.observe_fault(context, AcquisitionFault::UsbBusy, true)?;
        } else if !self.camera_open {
            self.trigger_reconcile(context, CameraReconcileTrigger::HotplugAttach, now_ns)?;
            let generation = self.pending_camera_generation();
            let camera = enumerated_camera();
            self.finish_probe(
                context,
                CameraProbeOutcome::Enumerated(vec![camera]),
                now_ns,
            )?;
            self.open_camera_session();
            self.camera_reconnects = self.camera_reconnects.saturating_add(1);
            emit(
                context,
                AcquisitionTraceEvent::Camera {
                    action: AcquisitionCameraAction::Reopened,
                    generation,
                    devices: 1,
                    attempt: 1,
                },
            )?;
        }
        self.trigger_reconcile(context, CameraReconcileTrigger::ManualReconnectAll, now_ns)?;
        let reconnect_generation = self.pending_camera_generation();
        let camera = enumerated_camera();
        self.finish_probe(
            context,
            CameraProbeOutcome::OpenSucceeded {
                identity: camera.identity(PROVIDER),
            },
            now_ns,
        )?;
        emit(
            context,
            AcquisitionTraceEvent::Camera {
                action: AcquisitionCameraAction::Opened,
                generation: reconnect_generation,
                devices: 1,
                attempt: 1,
            },
        )?;
        let initial = initial_state_from_sensor(
            &DeviceSensorConfiguration::default(),
            SESSION_GENERATION,
            ACCUMULATION_MS,
            TARGET_FPS,
        )
        .ok()
        .ok_or(SimulationError::Invariant { code: 101 })?;
        let idle_phase = initial.recording.phase;
        self.config.replace(initial.clone());
        let mut invalid = initial.clone();
        invalid.request_id = 2;
        invalid.visualization.target_fps = 0;
        let invalid_decision = self
            .config
            .apply_request(invalid, false, false, idle_phase, false);
        if !matches!(
            invalid_decision,
            CameraConfigurationDecision::Rejected {
                category: FailureCategory::CameraConfiguration,
                ..
            }
        ) {
            return Err(SimulationError::Invariant { code: 102 });
        }
        emit(
            context,
            AcquisitionTraceEvent::Configuration {
                decision: AcquisitionConfigurationDecision::RejectedInvalid,
                request_id: 2,
                session_generation: SESSION_GENERATION,
            },
        )?;
        self.observe_fault(context, AcquisitionFault::BadConfiguration, true)?;
        let base = self
            .config
            .state()
            .cloned()
            .ok_or(SimulationError::Invariant { code: 103 })?;
        let mut stale_generation = base;
        stale_generation.request_id = 3;
        stale_generation.session_generation = SESSION_GENERATION.saturating_sub(1);
        stale_generation.requested.enable_external_trigger =
            !stale_generation.requested.enable_external_trigger;
        let stale_decision =
            self.config
                .apply_request(stale_generation, false, false, idle_phase, false);
        if !matches!(stale_decision, CameraConfigurationDecision::StaleGeneration) {
            return Err(SimulationError::Invariant { code: 104 });
        }
        emit(
            context,
            AcquisitionTraceEvent::Configuration {
                decision: AcquisitionConfigurationDecision::RejectedStaleGeneration,
                request_id: 3,
                session_generation: SESSION_GENERATION.saturating_sub(1),
            },
        )?;
        let mut request = self
            .config
            .state()
            .cloned()
            .ok_or(SimulationError::Invariant { code: 105 })?;
        request.request_id = 3;
        request.session_generation = SESSION_GENERATION;
        request.requested.enable_external_trigger = !request.requested.enable_external_trigger;
        let apply_decision = self
            .config
            .apply_request(request, false, false, idle_phase, false);
        if !matches!(
            apply_decision,
            CameraConfigurationDecision::BeginSensorApply
        ) {
            return Err(SimulationError::Invariant { code: 106 });
        }
        emit(
            context,
            AcquisitionTraceEvent::Configuration {
                decision: AcquisitionConfigurationDecision::BeginSensorApply,
                request_id: 3,
                session_generation: SESSION_GENERATION,
            },
        )?;
        let ticket = CameraConfigurationTicket::new(SESSION_GENERATION, 3);
        if !self.config.begin_sensor_call(ticket) {
            return Err(SimulationError::Invariant { code: 107 });
        }
        let stale_ticket = self
            .config
            .reconcile_submission(Ok(Some(CameraConfigurationSubmission {
                ticket: CameraConfigurationTicket::new(SESSION_GENERATION, 2),
                status: CameraConfigurationCallStatus::DriverCallReturned,
            })))
            .ok()
            .ok_or(SimulationError::Invariant { code: 108 })?;
        if !matches!(
            stale_ticket,
            Some(CameraConfigurationDecision::Rejected {
                category: FailureCategory::ConfigurationStaleCompletion,
                ..
            })
        ) {
            return Err(SimulationError::Invariant { code: 109 });
        }
        emit(
            context,
            AcquisitionTraceEvent::Configuration {
                decision: AcquisitionConfigurationDecision::RejectedStaleTicket,
                request_id: 2,
                session_generation: SESSION_GENERATION,
            },
        )?;
        if !self.config.recording_requires_reopen() {
            return Err(SimulationError::Invariant { code: 110 });
        }
        if fault == Some(AcquisitionFault::ConfigurationStaleTicket) {
            let lost = self
                .config
                .reconcile_submission(Ok(Some(CameraConfigurationSubmission {
                    ticket,
                    status: CameraConfigurationCallStatus::NotificationLost,
                })))
                .ok()
                .ok_or(SimulationError::Invariant { code: 111 })?;
            if lost.is_none() || !self.config.is_quarantined() {
                return Err(SimulationError::Invariant { code: 112 });
            }
            emit(
                context,
                AcquisitionTraceEvent::Configuration {
                    decision: AcquisitionConfigurationDecision::Quarantined,
                    request_id: 3,
                    session_generation: SESSION_GENERATION,
                },
            )?;
            self.reopen_camera_session()?;
            self.session_reopens = self.session_reopens.saturating_add(1);
            let previous = self
                .config
                .state()
                .cloned()
                .ok_or(SimulationError::Invariant { code: 113 })?;
            let reopened =
                reopened_state_from_sensor(&previous.requested, &previous, REOPENED_GENERATION)
                    .ok()
                    .ok_or(SimulationError::Invariant { code: 114 })?;
            let mut fresh = CameraConfigurationRuntime::new();
            fresh.replace(reopened);
            self.config = fresh;
            emit(
                context,
                AcquisitionTraceEvent::Configuration {
                    decision: AcquisitionConfigurationDecision::ReopenedReadback,
                    request_id: 1,
                    session_generation: REOPENED_GENERATION,
                },
            )?;
            self.config_readbacks = self.config_readbacks.saturating_add(1);
            self.observe_fault(context, AcquisitionFault::ConfigurationStaleTicket, true)?;
        } else {
            let good = self
                .config
                .reconcile_submission(Ok(Some(CameraConfigurationSubmission {
                    ticket,
                    status: CameraConfigurationCallStatus::DriverCallReturned,
                })))
                .ok()
                .ok_or(SimulationError::Invariant { code: 115 })?;
            if good.is_none() {
                return Err(SimulationError::Invariant { code: 116 });
            }
            emit(
                context,
                AcquisitionTraceEvent::Configuration {
                    decision: AcquisitionConfigurationDecision::DriverCallReturned,
                    request_id: 3,
                    session_generation: SESSION_GENERATION,
                },
            )?;
            self.reopen_camera_session()?;
            self.session_reopens = self.session_reopens.saturating_add(1);
            let previous = self
                .config
                .state()
                .cloned()
                .ok_or(SimulationError::Invariant { code: 117 })?;
            let reopened =
                reopened_state_from_sensor(&previous.requested, &previous, REOPENED_GENERATION)
                    .ok()
                    .ok_or(SimulationError::Invariant { code: 118 })?;
            self.config.replace(reopened);
            emit(
                context,
                AcquisitionTraceEvent::Configuration {
                    decision: AcquisitionConfigurationDecision::ReopenedReadback,
                    request_id: 1,
                    session_generation: REOPENED_GENERATION,
                },
            )?;
            self.config_readbacks = self.config_readbacks.saturating_add(1);
        }
        if self.config.recording_requires_reopen() {
            return Err(SimulationError::Invariant { code: 119 });
        }
        Ok(())
    }

    fn step_hot_pixel_and_decode(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        _fault: Option<AcquisitionFault>,
    ) -> Result<(), SimulationError> {
        let Some(start_report) = self
            .core
            .as_mut()
            .map(|core| core.hot_pixel_mut().start_baseline(false, 1))
        else {
            return Err(SimulationError::Invariant { code: 20 });
        };
        if start_report.status != HotPixelBaselineStatus::Running {
            return Err(SimulationError::Invariant { code: 130 });
        }
        emit(
            context,
            AcquisitionTraceEvent::HotPixel {
                status: AcquisitionHotPixelStatus::Running,
                generation: start_report.generation,
                candidates: start_report.candidate_count,
                mask_words: start_report.pixel_mask.len() as u64,
                evidence_available: false,
            },
        )?;
        let mut events = Vec::with_capacity(260);
        for index in 0..240_u64 {
            events.push(NativeEvent {
                t_us: index.saturating_mul(10),
                x: 9,
                y: 9,
                on: true,
            });
        }
        for index in 0..20_u64 {
            events.push(NativeEvent {
                t_us: index.saturating_mul(100),
                x: 3,
                y: 4,
                on: true,
            });
        }
        let baseline_batch = Arc::new(CapturedBatch {
            events,
            triggers: vec![NativeTrigger {
                t_us: 5_000,
                id: 1,
                rising: true,
            }],
            sensor_clock_us: 5_000,
            received_monotonic_ns: 5_000_000,
            health: None,
        });
        self.route_batch(context, now_ns, baseline_batch, None)?;
        let regression_batch = self.build_batch(4_000, 4, 0);
        self.route_batch(context, now_ns, regression_batch, None)?;
        let overflow_failure = AcquisitionFailure::new(
            AcquisitionFailureKind::TransportOverflow,
            "simulated camera transport overflow",
        );
        let _ = overflow_failure.category();
        self.protocol_overflows = self.protocol_overflows.saturating_add(1);
        self.observe_fault(context, AcquisitionFault::ProtocolOverflow, true)?;
        let decode_failure = AcquisitionFailure::new(
            AcquisitionFailureKind::PacketUnaligned,
            "simulated EVT3 decode error",
        );
        let _ = decode_failure.category();
        self.decode_errors = self.decode_errors.saturating_add(1);
        self.observe_fault(context, AcquisitionFault::DecodeError, true)?;
        self.pump_preview(context)?;
        let Some(report) = self
            .core
            .as_mut()
            .map(|core| core.hot_pixel_mut().stop_baseline(1))
        else {
            return Err(SimulationError::Invariant { code: 20 });
        };
        if report.status != HotPixelBaselineStatus::Completed || report.candidate_count == 0 {
            return Err(SimulationError::Invariant { code: 131 });
        }
        let packet = hot_pixel_report_packet(&report)
            .ok()
            .ok_or(SimulationError::Invariant { code: 132 })?;
        if packet.is_empty() {
            return Err(SimulationError::Invariant { code: 133 });
        }
        self.hot_pixel_candidates = report.candidate_count;
        self.hot_pixel_packet_bytes = packet.len();
        let evidence_available = matches!(
            self.core
                .as_ref()
                .map(|core| core.hot_pixel().recording_evidence()),
            Some(HotPixelRecordingEvidence::Available(_))
        );
        if !evidence_available {
            return Err(SimulationError::Invariant { code: 134 });
        }
        emit(
            context,
            AcquisitionTraceEvent::HotPixel {
                status: AcquisitionHotPixelStatus::Completed,
                generation: report.generation,
                candidates: report.candidate_count,
                mask_words: report.pixel_mask.len() as u64,
                evidence_available: true,
            },
        )?;
        if let Some(core) = self.core.as_mut() {
            core.hot_pixel_mut().invalidate_for_mask_apply();
        }
        emit(
            context,
            AcquisitionTraceEvent::HotPixel {
                status: AcquisitionHotPixelStatus::Completed,
                generation: report.generation,
                candidates: report.candidate_count,
                mask_words: report.pixel_mask.len() as u64,
                evidence_available: false,
            },
        )?;
        Ok(())
    }

    fn step_start_recording(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        fault: Option<AcquisitionFault>,
    ) -> Result<(), SimulationError> {
        let bad_begin = {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            core.begin_raw_recording("trial.evt3", "trial.evt3")
        };
        match bad_begin {
            Err(error) if error.kind == RecordingStartFailureKind::Destination => {}
            _ => return Err(SimulationError::Invariant { code: 140 }),
        }
        self.start_rejections = self.start_rejections.saturating_add(1);
        emit(
            context,
            AcquisitionTraceEvent::StartRejected {
                failure: AcquisitionStartFailure::Destination,
            },
        )?;
        let configuration = recording_start_configuration(
            "trial.mcap",
            false,
            self.config.state(),
            None,
            self.config.recording_requires_reopen(),
        )
        .ok()
        .ok_or(SimulationError::Invariant { code: 141 })?;
        let request = RecordingStorageRequest {
            recording_path: "trial.mcap".to_owned(),
            raw_path: "trial.evt3".to_owned(),
            info: device_info(),
            model: CameraModelId::new("prophesee_evk4"),
            configuration: configuration.clone(),
        };
        let handle = if fault == Some(AcquisitionFault::StorageStartFailure) {
            self.storage.fail_create_once = true;
            if self.storage.create_recording(&request).is_ok() {
                return Err(SimulationError::Invariant { code: 142 });
            }
            self.start_rejections = self.start_rejections.saturating_add(1);
            let handle = self
                .storage
                .create_recording(&request)
                .ok()
                .ok_or(SimulationError::Invariant { code: 143 })?;
            self.observe_fault(context, AcquisitionFault::StorageStartFailure, true)?;
            handle
        } else {
            self.storage
                .create_recording(&request)
                .ok()
                .ok_or(SimulationError::Invariant { code: 144 })?
        };
        self.storage_handle = Some(handle);
        let epoch = {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            core.begin_raw_recording("trial.mcap", "trial.evt3")
                .ok()
                .ok_or(SimulationError::Invariant { code: 145 })?
        };
        let sequence = epoch.sequence();
        self.epoch = Some(epoch);
        self.epoch_sequence = sequence;
        emit(
            context,
            AcquisitionTraceEvent::Recording {
                state: AcquisitionRecordingState::Starting,
                epoch: sequence,
            },
        )?;
        emit(
            context,
            AcquisitionTraceEvent::Recording {
                state: AcquisitionRecordingState::Recording,
                epoch: sequence,
            },
        )?;
        let start_entry = RecordingQueueEntry::start("trial.mcap", &configuration, handle);
        {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            core.queue_mut()
                .push_control(start_entry)
                .ok()
                .ok_or(SimulationError::Invariant { code: 146 })?;
            if core.queue_mut().pop().is_none() {
                return Err(SimulationError::Invariant { code: 147 });
            }
            core.queue_mut().complete_start_operation(true);
            core.rerun_mut().handle_command(RerunCommand::Enable);
        }
        self.emit_rerun_snapshot(context, Some(AcquisitionRerunState::Connecting))?;
        if let Some(core) = self.core.as_mut() {
            core.rerun_mut().connected();
        }
        self.emit_rerun_snapshot(context, Some(AcquisitionRerunState::Connected))?;
        if fault == Some(AcquisitionFault::QueueOverflow) {
            let overflow_batch = self.build_batch(10_000, 8, 0);
            let item_bytes = overflow_batch
                .retained_bytes()
                .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
            let limits = RecordingQueueLimits {
                pending_bytes: item_bytes.saturating_add(1),
                raw_piezo_bytes: 1_024,
                start_configuration_bytes: 1_024,
                control_limit: 4,
                failure_reserve: 2,
                max_items: 8,
            };
            let mut small = RecordingQueueCore::with_limits(limits);
            small
                .push_batch(Arc::clone(&overflow_batch))
                .ok()
                .ok_or(SimulationError::Invariant { code: 148 })?;
            if small.push_batch(overflow_batch).is_ok() {
                return Err(SimulationError::Invariant { code: 149 });
            }
            small
                .verify_invariants()
                .ok()
                .ok_or(SimulationError::Invariant { code: 150 })?;
            if small.overflow_aborts() != 1 {
                return Err(SimulationError::Invariant { code: 151 });
            }
            self.queue_overflow_aborts = small.overflow_aborts();
            if let Some(core) = self.core.as_mut() {
                core.note_derived_failure(DerivedOutputFailure::new(
                    DerivedOutputFailureKind::AdmissionOverflow,
                    "simulated recording queue overflow",
                ));
            }
            self.derived_failed = true;
            emit(
                context,
                AcquisitionTraceEvent::Channel {
                    channel: AcquisitionChannel::DerivedMcap,
                    health: AcquisitionChannelHealth::Failed,
                },
            )?;
            emit(
                context,
                AcquisitionTraceEvent::Bounds {
                    channel: AcquisitionChannel::DerivedMcap,
                    bytes: small.queued_bytes() as u64,
                    byte_limit: limits.pending_bytes as u64,
                    count: small.len() as u64,
                    count_limit: limits.max_items as u64,
                },
            )?;
            self.observe_fault(context, AcquisitionFault::QueueOverflow, true)?;
        }
        for _ in 0..3 {
            let clock = self.advance_sensor_clock();
            let event_count = 6 + self.rng_data.below(5) as usize;
            let batch = self.build_batch(clock, event_count, 0);
            self.route_batch(context, now_ns, batch, Some(epoch))?;
        }
        self.drain_recording(context, now_ns)?;
        self.route_piezo_batch(context, now_ns, Some(epoch), 4)?;
        self.drain_recording(context, now_ns)?;
        self.pump_preview(context)?;
        Ok(())
    }

    fn step_consumers(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        fault: Option<AcquisitionFault>,
    ) -> Result<(), SimulationError> {
        let Some(epoch) = self.epoch else {
            return Err(SimulationError::Invariant { code: 160 });
        };
        if fault == Some(AcquisitionFault::FailedRerunConsumer) {
            if let Some(core) = self.core.as_mut() {
                core.note_rerun_failure("simulated rerun viewer failure");
            }
            emit(
                context,
                AcquisitionTraceEvent::Channel {
                    channel: AcquisitionChannel::Rerun,
                    health: AcquisitionChannelHealth::Failed,
                },
            )?;
            self.emit_rerun_snapshot(context, Some(AcquisitionRerunState::Failed))?;
            if let Some(core) = self.core.as_mut() {
                core.rerun_mut().handle_command(RerunCommand::Enable);
            }
            self.emit_rerun_snapshot(context, Some(AcquisitionRerunState::Connecting))?;
            if let Some(core) = self.core.as_mut() {
                core.rerun_mut().connected();
            }
            self.emit_rerun_snapshot(context, Some(AcquisitionRerunState::Connected))?;
            if let Some(core) = self.core.as_mut() {
                core.channels_mut()
                    .reset_for_new_recording(ChannelId::Rerun);
            }
            emit(
                context,
                AcquisitionTraceEvent::Channel {
                    channel: AcquisitionChannel::Rerun,
                    health: AcquisitionChannelHealth::Healthy,
                },
            )?;
            self.rerun_failures_recovered = self.rerun_failures_recovered.saturating_add(1);
            self.observe_fault(context, AcquisitionFault::FailedRerunConsumer, true)?;
        }
        let skipped_before = self
            .preview
            .as_ref()
            .map_or(0, |preview| preview.stats().skipped_batches);
        let rerun_skipped_before = self
            .core
            .as_ref()
            .map_or(0, |core| core.rerun().skipped_batches());
        if fault == Some(AcquisitionFault::FailedPreviewConsumer)
            && let Some(preview) = self.preview.as_mut()
        {
            preview.renderer_mut().fail_next_update = true;
        }
        for _ in 0..2 {
            let clock = self.advance_sensor_clock();
            let event_count = 8 + self.rng_data.below(4) as usize;
            let batch = self.build_batch(clock, event_count, 0);
            self.route_batch(context, now_ns, batch, Some(epoch))?;
        }
        self.drain_recording(context, now_ns)?;
        let skipped_after = self
            .preview
            .as_ref()
            .map_or(0, |preview| preview.stats().skipped_batches);
        if skipped_after > skipped_before {
            self.observe_fault(context, AcquisitionFault::SlowPreviewConsumer, true)?;
        }
        let rerun_skipped_after = self
            .core
            .as_ref()
            .map_or(0, |core| core.rerun().skipped_batches());
        if rerun_skipped_after > rerun_skipped_before {
            self.observe_fault(context, AcquisitionFault::SlowRerunConsumer, true)?;
        }
        self.emit_rerun_snapshot(context, None)?;
        let recoveries_before = self.preview_failures_recovered;
        self.pump_preview(context)?;
        if fault == Some(AcquisitionFault::FailedPreviewConsumer) {
            if self.preview_failures_recovered == recoveries_before {
                return Err(SimulationError::Invariant { code: 161 });
            }
            self.observe_fault(context, AcquisitionFault::FailedPreviewConsumer, true)?;
            let clock = self.advance_sensor_clock();
            let event_count = 8 + self.rng_data.below(4) as usize;
            let batch = self.build_batch(clock, event_count, 0);
            self.route_batch(context, now_ns, batch, Some(epoch))?;
            self.drain_recording(context, now_ns)?;
            self.pump_preview(context)?;
        }
        self.route_piezo_batch(context, now_ns, Some(epoch), 2)?;
        self.drain_recording(context, now_ns)?;
        if let Some(core) = self.core.as_mut() {
            let _ = core.rerun_mut().take_batch();
            let _ = core.rerun_mut().take_piezo();
        }
        self.emit_rerun_snapshot(context, None)?;
        Ok(())
    }

    fn step_more_acquisition(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        fault: Option<AcquisitionFault>,
    ) -> Result<(), SimulationError> {
        let Some(epoch) = self.epoch else {
            return Err(SimulationError::Invariant { code: 170 });
        };
        if let Some(report) = self
            .core
            .as_mut()
            .map(|core| core.hot_pixel_mut().start_baseline(true, 2))
        {
            emit(
                context,
                AcquisitionTraceEvent::HotPixel {
                    status: AcquisitionHotPixelStatus::Rejected,
                    generation: report.generation,
                    candidates: report.candidate_count,
                    mask_words: report.pixel_mask.len() as u64,
                    evidence_available: false,
                },
            )?;
        }
        if fault == Some(AcquisitionFault::StorageDerivedFailure) {
            self.storage.fail_derived_submit_once = true;
            let before = self.derived_failed;
            let clock = self.advance_sensor_clock();
            let event_count = 8 + self.rng_data.below(4) as usize;
            let batch = self.build_batch(clock, event_count, 0);
            self.route_batch(context, now_ns, batch, Some(epoch))?;
            self.drain_recording(context, now_ns)?;
            if before || !self.derived_failed {
                return Err(SimulationError::Invariant { code: 171 });
            }
            self.observe_fault(context, AcquisitionFault::StorageDerivedFailure, true)?;
            let clock = self.advance_sensor_clock();
            let event_count = 8 + self.rng_data.below(4) as usize;
            let batch = self.build_batch(clock, event_count, 0);
            self.route_batch(context, now_ns, batch, Some(epoch))?;
            self.drain_recording(context, now_ns)?;
            self.pump_preview(context)?;
        } else {
            for _ in 0..2 {
                let clock = self.advance_sensor_clock();
                let event_count = 8 + self.rng_data.below(4) as usize;
                let batch = self.build_batch(clock, event_count, 0);
                self.route_batch(context, now_ns, batch, Some(epoch))?;
            }
            self.drain_recording(context, now_ns)?;
            self.pump_preview(context)?;
        }
        if fault == Some(AcquisitionFault::StoragePiezoFailure) {
            self.storage.fail_piezo_spool_once = true;
            let before = self.piezo_spool_failed;
            self.route_piezo_batch(context, now_ns, Some(epoch), 3)?;
            self.drain_recording(context, now_ns)?;
            if before || !self.piezo_spool_failed {
                return Err(SimulationError::Invariant { code: 172 });
            }
            self.observe_fault(context, AcquisitionFault::StoragePiezoFailure, true)?;
        } else {
            self.route_piezo_batch(context, now_ns, Some(epoch), 3)?;
            self.drain_recording(context, now_ns)?;
        }
        if let Some(core) = self.core.as_mut() {
            let _ = core.rerun_mut().take_batch();
            let _ = core.rerun_mut().take_piezo();
        }
        self.emit_rerun_snapshot(context, None)?;
        Ok(())
    }

    fn step_pause_resume(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        _fault: Option<AcquisitionFault>,
    ) -> Result<(), SimulationError> {
        let Some(epoch) = self.epoch else {
            return Err(SimulationError::Invariant { code: 180 });
        };
        self.update_preview_settings(context, true)?;
        let clock = self.advance_sensor_clock();
        let event_count = 8 + self.rng_data.below(4) as usize;
        let batch = self.build_batch(clock, event_count, 0);
        self.route_batch(context, now_ns, batch, Some(epoch))?;
        self.drain_recording(context, now_ns)?;
        self.update_preview_settings(context, false)?;
        let clock = self.advance_sensor_clock();
        let event_count = 8 + self.rng_data.below(4) as usize;
        let batch = self.build_batch(clock, event_count, 0);
        self.route_batch(context, now_ns, batch, Some(epoch))?;
        self.drain_recording(context, now_ns)?;
        self.pump_preview(context)?;
        if let Some(core) = self.core.as_mut() {
            let _ = core.rerun_mut().take_batch();
            let _ = core.rerun_mut().take_piezo();
        }
        self.emit_rerun_snapshot(context, None)?;
        Ok(())
    }

    fn step_finalize(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        fault: Option<AcquisitionFault>,
    ) -> Result<(), SimulationError> {
        let Some(epoch) = self.epoch else {
            return Err(SimulationError::Invariant { code: 190 });
        };
        let Some(handle) = self.storage_handle else {
            return Err(SimulationError::Invariant { code: 191 });
        };
        emit(
            context,
            AcquisitionTraceEvent::Recording {
                state: AcquisitionRecordingState::Flushing,
                epoch: self.epoch_sequence,
            },
        )?;
        self.drain_recording(context, now_ns)?;
        if fault == Some(AcquisitionFault::StorageRawFailure) {
            self.storage.fail_raw_finish_once = true;
        }
        if fault == Some(AcquisitionFault::StorageMcapFinishFailure) {
            self.storage.fail_mcap_finish_once = true;
        }
        let completed_unix_ns = EPOCH_UNIX_BASE_NS.saturating_add(now_ns);
        let raw_receipt = self.storage.finish_raw(handle, None, completed_unix_ns);
        let raw_complete_receipt = raw_receipt.complete && raw_receipt.failure.is_none();
        let raw_blocks_admitted_receipt = raw_receipt.blocks_admitted;
        let raw_blocks_written_receipt = raw_receipt.blocks_written;
        let raw_bytes_written_receipt = raw_receipt.bytes_written;
        let raw_failure = raw_receipt.failure.clone();
        self.raw_blocks_final_written = raw_blocks_written_receipt;
        self.raw_bytes_final_written = raw_bytes_written_receipt;
        let now = MonoTime::from_nanoseconds(now_ns);
        {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            core.complete_raw_recording(RawRecordingCompletion {
                epoch,
                complete: raw_complete_receipt,
                blocks_admitted: raw_blocks_admitted_receipt,
                blocks_written: raw_blocks_written_receipt,
                bytes_written: raw_bytes_written_receipt,
                failure: raw_failure.as_deref(),
                now,
            });
        }
        if !raw_complete_receipt {
            if !self.raw_failed {
                self.raw_failed = true;
                emit(
                    context,
                    AcquisitionTraceEvent::Channel {
                        channel: AcquisitionChannel::RawEvidence,
                        health: AcquisitionChannelHealth::Failed,
                    },
                )?;
            }
            if fault == Some(AcquisitionFault::StorageRawFailure) {
                self.observe_fault(context, AcquisitionFault::StorageRawFailure, true)?;
            }
        }
        let derived_unavailable = self.derived_failed
            || self
                .core
                .as_ref()
                .is_some_and(|core| core.channels().is_failed(ChannelId::DerivedMcap));
        if derived_unavailable {
            self.derived_failed = true;
            let message = "derived MCAP unavailable";
            if let Some(core) = self.core.as_mut() {
                core.complete_derived_recording(epoch, 0, 0, 0, 0, Some(message));
                core.stats_mut()
                    .derived
                    .derivation_failed(DerivedOutputFailure::recovery(message));
            }
        } else {
            match self.storage.finish_mcap(handle, completed_unix_ns) {
                Ok(receipt) => {
                    if let Some(core) = self.core.as_mut() {
                        core.complete_derived_recording(
                            epoch,
                            receipt.events_written,
                            receipt.triggers_written,
                            receipt.piezo_samples_written,
                            receipt.bytes_written,
                            None,
                        );
                    }
                }
                Err(error) => {
                    let message = error.to_string();
                    self.derived_failed = true;
                    if let Some(core) = self.core.as_mut() {
                        core.note_derived_failure(DerivedOutputFailure::finish(message.clone()));
                    }
                    emit(
                        context,
                        AcquisitionTraceEvent::Channel {
                            channel: AcquisitionChannel::DerivedMcap,
                            health: AcquisitionChannelHealth::Failed,
                        },
                    )?;
                    if let Some(core) = self.core.as_mut() {
                        core.complete_derived_recording(epoch, 0, 0, 0, 0, Some(message.as_str()));
                        core.stats_mut()
                            .derived
                            .derivation_failed(DerivedOutputFailure::recovery(message));
                    }
                    if fault == Some(AcquisitionFault::StorageMcapFinishFailure) {
                        self.observe_fault(
                            context,
                            AcquisitionFault::StorageMcapFinishFailure,
                            true,
                        )?;
                    }
                }
            }
        }
        let stop_pushed = {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            core.queue_mut()
                .push_control(RecordingQueueEntry::Stop)
                .is_ok()
        };
        if stop_pushed {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            if core.queue_mut().pop().is_none() {
                return Err(SimulationError::Invariant { code: 192 });
            }
            core.queue_mut().complete_control_operation();
        }
        let summary = {
            let Some(core) = self.core.as_ref() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            core.ledger()
                .verify_trial(epoch)
                .ok()
                .ok_or(SimulationError::Invariant { code: 193 })?
        };
        let (raw_complete, derived_complete, queue_empty) = {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            core.queue_mut().release_recording_start();
            (
                core.stats().raw.finalized(),
                core.stats().derived.is_complete(),
                core.queue().is_empty(),
            )
        };
        self.summary = Some(summary);
        self.raw_complete = raw_complete;
        self.derived_complete = derived_complete;
        emit(
            context,
            AcquisitionTraceEvent::Recording {
                state: if raw_complete {
                    AcquisitionRecordingState::Completed
                } else {
                    AcquisitionRecordingState::Failed
                },
                epoch: self.epoch_sequence,
            },
        )?;
        emit(
            context,
            AcquisitionTraceEvent::Finalize {
                raw_complete,
                derived_complete,
                queue_empty,
                admitted_events: summary.events_admitted,
                admitted_triggers: summary.triggers_admitted,
                admitted_piezo: summary.piezo_samples_admitted,
                derived_events: summary.mcap_events_written,
                derived_triggers: summary.mcap_triggers_written,
                derived_piezo: summary.mcap_piezo_written,
                raw_blocks_admitted: summary.raw_blocks_admitted,
                raw_blocks_written: self.raw_blocks_final_written,
            },
        )?;
        Ok(())
    }

    fn step_shutdown(
        &mut self,
        context: &mut ScenarioContext<'_>,
        _now_ns: u64,
        _fault: Option<AcquisitionFault>,
    ) -> Result<(), SimulationError> {
        self.cancel_preview_wake(context)?;
        if let Some(preview) = self.preview.as_mut() {
            preview.close();
        }
        if let Some(core) = self.core.as_mut() {
            core.rerun_mut().shutdown();
        }
        self.emit_rerun_snapshot(context, Some(AcquisitionRerunState::Disabled))?;
        if let Some(core) = self.core.as_mut() {
            core.shutdown();
        }
        loop {
            let entry = {
                let Some(core) = self.core.as_mut() else {
                    return Err(SimulationError::Invariant { code: 20 });
                };
                core.queue_mut().pop()
            };
            let Some(entry) = entry else {
                break;
            };
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            match entry {
                RecordingQueueEntry::Shutdown
                | RecordingQueueEntry::Stop
                | RecordingQueueEntry::Abort(_) => {
                    core.queue_mut().complete_control_operation();
                }
                _ => {}
            }
        }
        let (preview_closed, rerun_closed, queue_empty, failed_channels, total_channels) = {
            let Some(core) = self.core.as_ref() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            let preview_closed = self
                .preview
                .as_ref()
                .is_some_and(|preview| preview.slot().is_closed());
            let rerun_closed = core.rerun().lifecycle() == RerunLifecycle::Disabled;
            let queue_empty = core.queue().is_empty();
            let failed_channels = ChannelId::ALL
                .iter()
                .filter(|channel| core.channels().is_failed(**channel))
                .count() as u64;
            let total_channels = ChannelId::ALL.len() as u64;
            (
                preview_closed,
                rerun_closed,
                queue_empty,
                failed_channels,
                total_channels,
            )
        };
        self.failed_channels = failed_channels;
        emit(
            context,
            AcquisitionTraceEvent::Shutdown {
                preview_closed,
                rerun_closed,
                queue_empty,
                failed_channels,
                total_channels,
            },
        )?;
        self.shutdown_done = true;
        Ok(())
    }

    fn execute_step(
        &mut self,
        context: &mut ScenarioContext<'_>,
        ordinal: u32,
        fault: Option<AcquisitionFault>,
    ) -> Result<(), SimulationError> {
        let now_ns = context.now().nanoseconds();
        match ordinal {
            1 => self.step_camera_setup(context, now_ns, fault),
            2 => self.step_camera_reconnect_and_config(context, now_ns, fault),
            3 => self.step_hot_pixel_and_decode(context, now_ns, fault),
            4 => self.step_start_recording(context, now_ns, fault),
            5 => self.step_consumers(context, now_ns, fault),
            6 => self.step_more_acquisition(context, now_ns, fault),
            7 => self.step_pause_resume(context, now_ns, fault),
            8 => self.step_finalize(context, now_ns, fault),
            9 => self.step_shutdown(context, now_ns, fault),
            _ => Ok(()),
        }
    }
}

impl Simulation for AcquisitionSimulation {
    fn start(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let hot_pixel = HotPixelRuntime::new(HotPixelProfileState::Active(EVK4_HOT_PIXEL_PROFILE))
            .ok()
            .ok_or(SimulationError::Invariant { code: 3 })?;
        let preview_settings = PreviewSettings {
            accumulation_ms: ACCUMULATION_MS,
            target_fps: TARGET_FPS,
            paused: false,
            generation: 0,
            ..Default::default()
        };
        let geometry = SensorGeometry::new(SENSOR_WIDTH, SENSOR_HEIGHT)
            .ok()
            .ok_or(SimulationError::Invariant { code: 4 })?;
        let pipeline = PreviewPipeline::new(
            geometry,
            preview_settings.clone(),
            SimPreviewRenderer::new(),
            MonoTime::ZERO,
        )
        .ok()
        .ok_or(SimulationError::Invariant { code: 5 })?;
        self.preview = Some(pipeline);
        self.core = Some(AcquisitionCore::new(hot_pixel, preview_settings));
        self.emit_preview_snapshot(context, AcquisitionPreviewState::Live, None)?;
        self.next_ordinal = 1;
        self.schedule_main(context)
    }

    fn handle(
        &mut self,
        event: SimulationEvent,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        match event {
            SimulationEvent::Wake {
                wake_id,
                actor,
                reason,
                ..
            } => {
                if actor == ACQUISITION_ACTOR && reason == WakeReason::AcquisitionStep {
                    if self.pending_main != Some(wake_id) {
                        return Err(SimulationError::UnexpectedWake { actor, reason });
                    }
                    self.pending_main = None;
                    let ordinal = self.next_ordinal;
                    let fault = self.take_fault(context, ordinal)?;
                    self.execute_step(context, ordinal, fault)?;
                    if ordinal >= FINAL_STEP_ORDINAL {
                        self.complete = true;
                    } else {
                        self.next_ordinal = ordinal.saturating_add(1);
                        self.schedule_main(context)?;
                    }
                    Ok(())
                } else if actor == PREVIEW_ACTOR && reason == WakeReason::PreviewCadence {
                    if self.pending_preview != Some(wake_id) {
                        return Err(SimulationError::UnexpectedWake { actor, reason });
                    }
                    self.pending_preview = None;
                    let now = MonoTime::from_nanoseconds(context.now().nanoseconds());
                    let output = {
                        let Some(preview) = self.preview.as_mut() else {
                            return Ok(());
                        };
                        preview.worker_step(now)
                    };
                    self.handle_preview_output(context, output)?;
                    self.schedule_preview_wake(context)?;
                    Ok(())
                } else {
                    Err(SimulationError::UnexpectedWake { actor, reason })
                }
            }
            SimulationEvent::Message { message_id, to, .. } => {
                Err(SimulationError::UnexpectedMessage {
                    actor: to,
                    message_id,
                })
            }
        }
    }

    fn is_complete(&self) -> bool {
        self.complete && self.shutdown_done
    }

    fn canonical_output(&self) -> Result<Vec<u8>, SimulationError> {
        if !self.shutdown_done {
            return Err(SimulationError::Invariant { code: 200 });
        }
        let summary = self.summary.unwrap_or_default();
        let Some(core) = self.core.as_ref() else {
            return Err(SimulationError::Invariant { code: 201 });
        };
        let preview_skipped = self
            .preview
            .as_ref()
            .map_or(0, |preview| preview.stats().skipped_batches);
        let mut output = String::new();
        let _ = writeln!(output, "capture-sim-output 1");
        let _ = writeln!(output, "scenario=acquisition_recording");
        let _ = writeln!(output, "seed={}", self.seed.value());
        let _ = writeln!(output, "camera_opens={}", self.camera_opens);
        let _ = writeln!(output, "camera_reconnects={}", self.camera_reconnects);
        let _ = writeln!(output, "camera_retries={}", self.camera_retries);
        let _ = writeln!(output, "config_readbacks={}", self.config_readbacks);
        let _ = writeln!(output, "session_reopens={}", self.session_reopens);
        let _ = writeln!(output, "start_rejections={}", self.start_rejections);
        let _ = writeln!(output, "clock_regressions={}", self.clock_regressions);
        let _ = writeln!(output, "invalid_batches={}", self.invalid_batches);
        let _ = writeln!(output, "decode_errors={}", self.decode_errors);
        let _ = writeln!(output, "protocol_overflows={}", self.protocol_overflows);
        let _ = writeln!(output, "hot_pixel_candidates={}", self.hot_pixel_candidates);
        let _ = writeln!(
            output,
            "hot_pixel_packet_bytes={}",
            self.hot_pixel_packet_bytes
        );
        let _ = writeln!(output, "preview_frames={}", self.preview_frames);
        let _ = writeln!(output, "preview_skipped={preview_skipped}");
        let _ = writeln!(
            output,
            "preview_failures_recovered={}",
            self.preview_failures_recovered
        );
        let _ = writeln!(
            output,
            "rerun_sampled_events={}",
            core.rerun().sampled_events()
        );
        let _ = writeln!(
            output,
            "rerun_skipped_batches={}",
            core.rerun().skipped_batches()
        );
        let _ = writeln!(
            output,
            "rerun_failures_recovered={}",
            self.rerun_failures_recovered
        );
        let _ = writeln!(output, "faults_applied={}", self.faults_applied);
        let _ = writeln!(output, "faults_observed={}", self.faults_observed);
        let _ = writeln!(
            output,
            "queue_overflow_aborts={}",
            self.queue_overflow_aborts
        );
        let _ = writeln!(output, "admitted_events={}", summary.events_admitted);
        let _ = writeln!(output, "admitted_triggers={}", summary.triggers_admitted);
        let _ = writeln!(output, "admitted_piezo={}", summary.piezo_samples_admitted);
        let _ = writeln!(output, "derived_events={}", summary.mcap_events_written);
        let _ = writeln!(output, "derived_triggers={}", summary.mcap_triggers_written);
        let _ = writeln!(output, "derived_piezo={}", summary.mcap_piezo_written);
        let _ = writeln!(
            output,
            "raw_blocks_admitted={}",
            summary.raw_blocks_admitted
        );
        let _ = writeln!(
            output,
            "raw_blocks_written={}",
            self.raw_blocks_final_written
        );
        let _ = writeln!(output, "raw_bytes_admitted={}", summary.raw_bytes_admitted);
        let _ = writeln!(output, "raw_bytes_written={}", self.raw_bytes_final_written);
        let _ = writeln!(output, "raw_complete={}", self.raw_complete);
        let _ = writeln!(output, "derived_complete={}", self.derived_complete);
        let _ = writeln!(
            output,
            "recording_lifecycle={}",
            recording_lifecycle_name(core.stats().lifecycle())
        );
        let _ = writeln!(
            output,
            "raw_phase={}",
            raw_phase_name(core.stats().raw.phase())
        );
        let _ = writeln!(
            output,
            "derived_phase={}",
            core.stats().derived.phase.summary_label()
        );
        let _ = writeln!(output, "failed_channels={}", self.failed_channels);
        let failed_names = ChannelId::ALL
            .iter()
            .filter(|channel| core.channels().is_failed(**channel))
            .map(|channel| channel_trace(*channel).name())
            .collect::<Vec<_>>()
            .join(",");
        let _ = writeln!(output, "failed_channel_names={failed_names}");
        let _ = writeln!(
            output,
            "queue_pending_bytes={}",
            core.queue().pending_bytes()
        );
        let _ = writeln!(output, "queue_items={}", core.queue().len());
        let _ = writeln!(output, "piezo_spool_samples={}", self.storage.spool_samples);
        let bytes = output.into_bytes();
        if bytes.len() > MAX_RUN_OUTPUT_BYTES {
            return Err(SimulationError::OutputTooLarge {
                bytes: bytes.len(),
                limit: MAX_RUN_OUTPUT_BYTES,
            });
        }
        Ok(bytes)
    }
}
