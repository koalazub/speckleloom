use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::Arc;
use std::time::Duration;

use native_acquisition::{
    AcquisitionCore, AcquisitionFailure, AcquisitionFailureKind, BATCH_MAX_AGE, BatchRouting,
    CameraAmbiguityResolutionError, CameraBlock, CameraCatalog, CameraConfigurationCallStatus,
    CameraConfigurationDecision, CameraConfigurationRuntime, CameraConfigurationSubmission,
    CameraConfigurationTicket, CameraConnection, CameraDecoder, CameraDeviceEnumerator,
    CameraDiscoveryError, CameraIdentity, CameraModelId, CameraOpenErrorKind, CameraOpenFailure,
    CameraProbeOutcome, CameraReconcileAction, CameraReconcileTrigger, CameraReconciler,
    CameraRuntime, CameraRuntimeEvent, CameraSerial, CameraSessionCore, CameraUsbSpeed,
    CapturedBatch, ChannelId, DerivedOutputFailure, DerivedOutputFailureKind,
    DeviceSensorConfiguration, EnumeratedCamera, FailureCategory, FrameImage, HostTime,
    HotPixelBaselineStatus, HotPixelProfileState, HotPixelRecordingEvidence, HotPixelRuntime,
    LedgerSummary, McapStorageReceipt, MonoTime, PREVIEW_SLOT_BYTES_LIMIT, PiezoDrainOutcome,
    PiezoLink, PiezoMachine, PiezoPhase, PiezoStepOutput, PreviewPipeline, PreviewRenderer,
    PreviewSettings, PreviewWorkerOutput, RECORDING_BATCH_HANDOFF_OVERHEAD,
    RERUN_QUEUE_BYTES_LIMIT, RawBlockReceipt, RawEvidenceDerivationError,
    RawRecordingCompletion, RawStorageAbort, RawStorageReceipt, RawTrialPhase, ReaderClock,
    ReaderWaiter, ReconcileGeneration, RecordEpoch, RecordingQueueCore, RecordingQueueEntry,
    RecordingQueueLimits, RecordingStartFailureKind, RecordingStorage, RecordingStorageError,
    RecordingStorageFailure, RecordingStorageHandle, RecordingStorageOperation,
    RecordingStorageRequest, RecordingStorageSourceError, ReplaceLatestSlot, RerunCommand,
    RerunLifecycle, default_evk4_capabilities,
    hot_pixel_report_packet, initial_state_from_sensor, recording_start_configuration,
    reopened_state_from_sensor,
};
use native_stream_types::{
    EVK4_HOT_PIXEL_PROFILE, MAX_NATIVE_BATCH_EVENTS, NativeDeviceInfo, NativeDriverHealth,
    NativeEvent, NativeTrigger, PiezoBatch, SensorGeometry, decode_piezo_batch, encode_piezo_batch,
};

use crate::clock::SimDuration;
use crate::kernel::{ActorId, WakeId, WakeReason};
use crate::plan::{AcquisitionFault, FaultSpec, FaultTarget};
use crate::rng::{DetRng, RngDomain, RngStream, SimSeed};
use crate::runner::{
    MAX_RUN_OUTPUT_BYTES, ScenarioContext, SimulationCause, SimulationError, SimulationEvent,
};
use crate::scenarios::Simulation;
use crate::storage::{
    Crc32, DerivedMcapReservation, FaultOutcome, FaultPlan, FaultRule, FaultTrigger,
    FinalizationError, FinalizationErrorKind, IoErrorClass, McapChannel, McapRecording,
    PiezoSample as StoragePiezoSample, PiezoSpoolWriter, RAW_BLOCK_BODY_BYTES, RAW_BLOCK_MAGIC,
    RAW_COMPLETION_RECORD_BYTES, RAW_FILE_HEADER_BYTES, RAW_FILE_MAGIC, RAW_RECORD_HEADER_BYTES,
    RAW_RECORD_TRAILER_BYTES, RAW_RECORD_TRAILER_MAGIC, RawEvt3Recording, RecordingMarker,
    StorageError, StorageLimits, StorageLimitsError, Vfs, VfsOperation, VfsPath,
    encode_mcap_footer, encode_mcap_header, encode_mcap_record, piezo_spool_path,
    validate_mcap_path, validate_raw_path,
};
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
const RECORDING_PATH: &str = "trial.mcap";
const RAW_PATH: &str = "trial.evt3";
const PIEZO_SPOOL_PATH: &str = "trial.mcap.piezo.partial";
const PIEZO_PORT: &str = "cu.sim.piezo";
const SIM_CAMERA_MAGIC: [u8; 4] = *b"SCB1";
const RAW_BATCH_MAGIC: [u8; 4] = *b"RWB1";
const RAW_BATCH_HEADER_BYTES: usize = 20;
const RAW_EVENT_RECORD_BYTES: usize = 14;
const RAW_TRIGGER_RECORD_BYTES: usize = 10;
const CAMERA_ALTERNATE_SERIAL: &str = "EVK4-SIM-0002";
const CAMERA_UNKNOWN_SERIAL: &str = "EVK4-SIM-9999";
const RAW_RECORD_ATTACHMENT_MAGIC: [u8; 4] = *b"EVA1";
const RAW_RECORD_KIND_BLOCK: u16 = 1;
const RAW_RECORD_KIND_ATTACHMENT: u16 = 3;

fn push_output_line(output: &mut String, arguments: std::fmt::Arguments<'_>) {
    output.push_str(&arguments.to_string());
    output.push('\n');
}

fn emit(
    context: &mut ScenarioContext<'_>,
    event: AcquisitionTraceEvent,
) -> Result<(), SimulationError> {
    context.record_event(TraceEventKind::Acquisition {
        actor: ACQUISITION_ACTOR,
        event,
    })
}

fn enumerated_camera_with(serial: &str, address: u8) -> EnumeratedCamera {
    EnumeratedCamera {
        model: CameraModelId::new("prophesee_evk4"),
        display_name: "EVK4 Synthetic".to_owned(),
        serial: CameraSerial::Known(serial.to_owned()),
        bus_number: 1,
        address,
        speed: CameraUsbSpeed::Super,
    }
}

fn enumerated_camera() -> EnumeratedCamera {
    enumerated_camera_with(CAMERA_SERIAL, 2)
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

struct SimCameraDeviceEnumerator {
    attached: bool,
    ambiguity_candidates: bool,
    enumeration_failure: Option<CameraDiscoveryError>,
}

impl SimCameraDeviceEnumerator {
    fn new() -> Self {
        Self {
            attached: true,
            ambiguity_candidates: false,
            enumeration_failure: None,
        }
    }

    fn set_attached(&mut self, attached: bool) {
        self.attached = attached;
    }

    fn set_ambiguity_candidates(&mut self, enabled: bool) {
        self.ambiguity_candidates = enabled;
    }

    fn fail_next_enumeration(&mut self, error: CameraDiscoveryError) {
        self.enumeration_failure = Some(error);
    }

    fn clear_enumeration_failure(&mut self) {
        self.enumeration_failure = None;
    }
}

impl CameraDeviceEnumerator for SimCameraDeviceEnumerator {
    fn enumerate(&self) -> Result<Vec<EnumeratedCamera>, CameraDiscoveryError> {
        if let Some(error) = &self.enumeration_failure {
            return Err(error.clone());
        }
        if !self.attached {
            return Ok(Vec::new());
        }
        let mut cameras = Vec::with_capacity(2);
        cameras.push(enumerated_camera());
        if self.ambiguity_candidates {
            cameras.push(enumerated_camera_with(CAMERA_ALTERNATE_SERIAL, 3));
        }
        Ok(cameras)
    }
}

struct SimCameraRuntime {
    rng: DetRng,
    next_sensor_clock_us: u64,
    events: VecDeque<CameraRuntimeEvent>,
    configuration_updates: u64,
    polled_events: u64,
    fail_next_configuration: bool,
}

impl SimCameraRuntime {
    fn new(seed: SimSeed) -> Self {
        Self {
            rng: RngStream::new(seed, RngDomain::Transport, ACQUISITION_ACTOR, 1).generator(),
            next_sensor_clock_us: 0,
            events: VecDeque::new(),
            configuration_updates: 0,
            polled_events: 0,
            fail_next_configuration: false,
        }
    }

    fn next_sensor_clock(&mut self) -> u64 {
        let jitter = self.rng.below(200);
        let base = self.next_sensor_clock_us.max(5_000);
        let next = base.saturating_add(1_000).saturating_add(jitter);
        self.next_sensor_clock_us = next;
        next
    }

    fn push_camera_block(
        &mut self,
        events: Vec<NativeEvent>,
        triggers: Vec<NativeTrigger>,
        sensor_clock_us: u64,
        backlog_packets: u64,
        dropped_packets: Option<u64>,
        oldest_block_age_us: u64,
    ) {
        let bytes = encode_sim_camera_block(&events, &triggers, sensor_clock_us);
        let received_monotonic_ns = sensor_clock_us.saturating_mul(1_000);
        let received = HostTime::from_nanoseconds(
            received_monotonic_ns,
            EPOCH_UNIX_BASE_NS.saturating_add(received_monotonic_ns),
        );
        self.events
            .push_back(CameraRuntimeEvent::Block(CameraBlock {
                bytes,
                received,
                first_after_overflow: false,
                backlog_packets,
                oldest_block_age_us,
                dropped_packets,
            }));
    }

    fn generate_events(
        &mut self,
        event_count: usize,
        hot_pixel_events: usize,
        sensor_clock_us: u64,
    ) -> Vec<NativeEvent> {
        let base_t = sensor_clock_us.saturating_sub(event_count as u64);
        let mut events = Vec::with_capacity(event_count);
        for index in 0..event_count {
            let (x, y, on) = if index < hot_pixel_events {
                (9, 9, true)
            } else {
                let x = self.rng.below(u64::from(SENSOR_WIDTH)) as u16;
                let y = self.rng.below(u64::from(SENSOR_HEIGHT)) as u16;
                let on = self.rng.next_bool();
                (x, y, on)
            };
            events.push(NativeEvent {
                t_us: base_t.saturating_add(index as u64),
                x,
                y,
                on,
            });
        }
        events
    }

    fn push_generated_block(
        &mut self,
        events: Vec<NativeEvent>,
        triggers: Vec<NativeTrigger>,
        sensor_clock_us: u64,
        health_enabled: bool,
    ) {
        if health_enabled {
            let backlog_packets = self.rng.below(4);
            let oldest_block_age_us = 250_u64.saturating_add(self.rng.below(4).saturating_mul(250));
            self.push_camera_block(
                events,
                triggers,
                sensor_clock_us,
                backlog_packets,
                Some(0),
                oldest_block_age_us,
            );
        } else {
            self.push_camera_block(events, triggers, sensor_clock_us, 0, None, 0);
        }
    }

    fn enqueue_next_batch(&mut self, event_count: usize, hot_pixel_events: usize) {
        let sensor_clock_us = self.next_sensor_clock();
        let events = self.generate_events(event_count, hot_pixel_events, sensor_clock_us);
        let trigger_id = self.rng.below(4).saturating_add(1) as u8;
        let triggers = vec![NativeTrigger {
            t_us: sensor_clock_us,
            id: trigger_id,
            rising: true,
        }];
        let health_enabled = self.rng.next_bool();
        self.push_generated_block(events, triggers, sensor_clock_us, health_enabled);
    }

    fn enqueue_hot_pixel_baseline(&mut self) {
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
        let triggers = vec![NativeTrigger {
            t_us: 5_000,
            id: 1,
            rising: true,
        }];
        self.next_sensor_clock_us = self.next_sensor_clock_us.max(5_000);
        self.push_camera_block(events, triggers, 5_000, 0, None, 0);
    }

    fn enqueue_regressed_batch(&mut self, event_count: usize, sensor_clock_us: u64) {
        let events = self.generate_events(event_count, 0, sensor_clock_us);
        let triggers = vec![NativeTrigger {
            t_us: sensor_clock_us,
            id: 1,
            rising: true,
        }];
        self.push_camera_block(events, triggers, sensor_clock_us, 0, None, 0);
    }

    fn enqueue_overflow(&mut self) {
        self.events.push_back(CameraRuntimeEvent::Overflow);
    }

    fn enqueue_disconnected(&mut self) {
        self.events
            .push_back(CameraRuntimeEvent::Disconnected(CameraOpenFailure::new(
                CameraOpenErrorKind::Unavailable,
                "simulated camera hotplug disconnect",
            )));
    }
}

impl CameraRuntime for SimCameraRuntime {
    fn poll_event(&mut self, _now: HostTime) -> CameraRuntimeEvent {
        self.polled_events = self.polled_events.saturating_add(1);
        match self.events.pop_front() {
            Some(event) => event,
            None => CameraRuntimeEvent::Idle,
        }
    }

    fn backlog(&self) -> usize {
        self.events.len()
    }

    fn update_configuration(
        &mut self,
        configuration: &DeviceSensorConfiguration,
    ) -> Result<(), AcquisitionFailure> {
        let _ = configuration;
        self.configuration_updates = self.configuration_updates.saturating_add(1);
        if self.fail_next_configuration {
            self.fail_next_configuration = false;
            return Err(AcquisitionFailure::new(
                AcquisitionFailureKind::Configuration,
                "simulated camera configuration driver failure",
            ));
        }
        Ok(())
    }
}

struct SimCameraDecoder {
    fail_next_decode: bool,
    decoded_blocks: u64,
}

impl SimCameraDecoder {
    fn new() -> Self {
        Self {
            fail_next_decode: false,
            decoded_blocks: 0,
        }
    }
}

impl CameraDecoder for SimCameraDecoder {
    fn decode(&mut self, block: &CameraBlock) -> Result<Option<CapturedBatch>, AcquisitionFailure> {
        if self.fail_next_decode {
            self.fail_next_decode = false;
            return Err(AcquisitionFailure::new(
                AcquisitionFailureKind::PacketUnaligned,
                "simulated EVT3 decode error",
            ));
        }
        let batch = decode_sim_camera_block(
            &block.bytes,
            block.health(),
            block.received.monotonic.nanoseconds(),
        )?;
        self.decoded_blocks = self.decoded_blocks.saturating_add(1);
        Ok(Some(batch))
    }
}

fn encode_sim_camera_block(
    events: &[NativeEvent],
    triggers: &[NativeTrigger],
    sensor_clock_us: u64,
) -> Vec<u8> {
    let capacity = 20_usize
        .saturating_add(events.len().saturating_mul(13))
        .saturating_add(triggers.len().saturating_mul(10));
    let mut bytes = Vec::with_capacity(capacity);
    bytes.extend_from_slice(&SIM_CAMERA_MAGIC);
    bytes.extend_from_slice(&sensor_clock_us.to_le_bytes());
    bytes.extend_from_slice(&(events.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(triggers.len() as u32).to_le_bytes());
    for event in events {
        bytes.extend_from_slice(&event.t_us.to_le_bytes());
        bytes.extend_from_slice(&event.x.to_le_bytes());
        bytes.extend_from_slice(&event.y.to_le_bytes());
        bytes.push(u8::from(event.on));
    }
    for trigger in triggers {
        bytes.extend_from_slice(&trigger.t_us.to_le_bytes());
        bytes.push(trigger.id);
        bytes.push(u8::from(trigger.rising));
    }
    bytes
}

fn decode_block_failure() -> AcquisitionFailure {
    AcquisitionFailure::new(
        AcquisitionFailureKind::PacketUnaligned,
        "simulated camera block is malformed",
    )
}

struct SimBlockCursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> SimBlockCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], AcquisitionFailure> {
        let end = self
            .offset
            .checked_add(length)
            .ok_or_else(decode_block_failure)?;
        let slice = self
            .bytes
            .get(self.offset..end)
            .ok_or_else(decode_block_failure)?;
        self.offset = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, AcquisitionFailure> {
        match self.take(1)?.first().copied() {
            Some(value) => Ok(value),
            None => Err(decode_block_failure()),
        }
    }

    fn read_u16(&mut self) -> Result<u16, AcquisitionFailure> {
        match <[u8; 2]>::try_from(self.take(2)?) {
            Ok(bytes) => Ok(u16::from_le_bytes(bytes)),
            Err(_) => Err(decode_block_failure()),
        }
    }

    fn read_u32(&mut self) -> Result<u32, AcquisitionFailure> {
        match <[u8; 4]>::try_from(self.take(4)?) {
            Ok(bytes) => Ok(u32::from_le_bytes(bytes)),
            Err(_) => Err(decode_block_failure()),
        }
    }

    fn read_u64(&mut self) -> Result<u64, AcquisitionFailure> {
        match <[u8; 8]>::try_from(self.take(8)?) {
            Ok(bytes) => Ok(u64::from_le_bytes(bytes)),
            Err(_) => Err(decode_block_failure()),
        }
    }
}

fn decode_sim_camera_block(
    bytes: &[u8],
    health: Option<NativeDriverHealth>,
    received_monotonic_ns: u64,
) -> Result<CapturedBatch, AcquisitionFailure> {
    let mut cursor = SimBlockCursor::new(bytes);
    if cursor.take(4)? != &SIM_CAMERA_MAGIC[..] {
        return Err(decode_block_failure());
    }
    let sensor_clock_us = cursor.read_u64()?;
    let event_count = cursor.read_u32()? as usize;
    let trigger_count = cursor.read_u32()? as usize;
    if event_count > MAX_NATIVE_BATCH_EVENTS || trigger_count > MAX_NATIVE_BATCH_EVENTS {
        return Err(AcquisitionFailure::new(
            AcquisitionFailureKind::InvalidBatch,
            "simulated camera block batch exceeds native limit",
        ));
    }
    let event_bytes = event_count
        .checked_mul(13)
        .ok_or_else(decode_block_failure)?;
    let trigger_bytes = trigger_count
        .checked_mul(10)
        .ok_or_else(decode_block_failure)?;
    let required = event_bytes
        .checked_add(trigger_bytes)
        .ok_or_else(decode_block_failure)?;
    if cursor.remaining() < required {
        return Err(decode_block_failure());
    }
    let mut events = Vec::with_capacity(event_count);
    for _ in 0..event_count {
        let t_us = cursor.read_u64()?;
        let x = cursor.read_u16()?;
        let y = cursor.read_u16()?;
        let polarity = cursor.read_u8()?;
        if polarity > 1 {
            return Err(decode_block_failure());
        }
        events.push(NativeEvent {
            t_us,
            x,
            y,
            on: polarity == 1,
        });
    }
    let mut triggers = Vec::with_capacity(trigger_count);
    for _ in 0..trigger_count {
        let t_us = cursor.read_u64()?;
        let id = cursor.read_u8()?;
        let rising = cursor.read_u8()?;
        if rising > 1 {
            return Err(decode_block_failure());
        }
        triggers.push(NativeTrigger {
            t_us,
            id,
            rising: rising == 1,
        });
    }
    if cursor.remaining() != 0 {
        return Err(decode_block_failure());
    }
    Ok(CapturedBatch {
        events,
        triggers,
        sensor_clock_us,
        received_monotonic_ns,
        health,
    })
}

struct SimReaderClock {
    now_ns: Cell<u64>,
}

impl SimReaderClock {
    fn new() -> Self {
        Self {
            now_ns: Cell::new(0),
        }
    }

    fn advance_to(&self, nanoseconds: u64) {
        if nanoseconds > self.now_ns.get() {
            self.now_ns.set(nanoseconds);
        }
    }

    fn advance_by(&self, duration: Duration) -> MonoTime {
        let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        let next = self.now_ns.get().saturating_add(nanos);
        self.now_ns.set(next);
        MonoTime::from_nanoseconds(next)
    }
}

impl ReaderClock for SimReaderClock {
    fn now(&self) -> MonoTime {
        MonoTime::from_nanoseconds(self.now_ns.get())
    }
}

struct SimReaderWaiter {
    waits: Cell<u64>,
    waited_ns: Cell<u64>,
}

impl SimReaderWaiter {
    fn new() -> Self {
        Self {
            waits: Cell::new(0),
            waited_ns: Cell::new(0),
        }
    }

    fn waits(&self) -> u64 {
        self.waits.get()
    }

    fn waited_ns(&self) -> u64 {
        self.waited_ns.get()
    }
}

impl ReaderWaiter for SimReaderWaiter {
    fn wait(&self, duration: Duration) {
        self.waits.set(self.waits.get().saturating_add(1));
        let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        self.waited_ns
            .set(self.waited_ns.get().saturating_add(nanos));
    }
}

struct SimPiezoLink {
    queued_reads: VecDeque<Vec<u8>>,
    writes: Vec<Vec<u8>>,
    handshake_written: bool,
    ready_sent: bool,
}

impl SimPiezoLink {
    fn new() -> Self {
        Self {
            queued_reads: VecDeque::new(),
            writes: Vec::new(),
            handshake_written: false,
            ready_sent: false,
        }
    }

    fn queue_sample_lines(&mut self, chunk: Vec<u8>) {
        self.queued_reads.push_back(chunk);
    }

    fn write_count(&self) -> u64 {
        self.writes.len() as u64
    }
}

impl PiezoLink for SimPiezoLink {
    fn read(&mut self, buffer: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        if !self.handshake_written {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "simulated piezo handshake not started",
            ));
        }
        if !self.ready_sent {
            let ready: &[u8] = b"# piezo-rp2040 v1\n# piezo state=ready\n";
            let count = ready.len().min(buffer.len());
            for (destination, source) in buffer.iter_mut().zip(ready.iter()).take(count) {
                *destination = *source;
            }
            self.ready_sent = true;
            return Ok(count);
        }
        let Some(bytes) = self.queued_reads.pop_front() else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "simulated piezo read timeout",
            ));
        };
        let count = bytes.len().min(buffer.len());
        for (destination, source) in buffer.iter_mut().zip(bytes.iter()).take(count) {
            *destination = *source;
        }
        if count < bytes.len() {
            let remaining: Vec<u8> = bytes.iter().skip(count).copied().collect();
            self.queued_reads.push_front(remaining);
        }
        Ok(count)
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writes.push(bytes.to_vec());
        if bytes == &b"\x03\x03\x04"[..] {
            self.handshake_written = true;
            self.ready_sent = false;
        } else if bytes == &b"\x03"[..] {
            self.ready_sent = false;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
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

enum SimCameraPoll {
    Batch(Arc<CapturedBatch>),
    Idle,
    Overflow,
    Disconnected(CameraOpenFailure),
    Failure(AcquisitionFailure),
}

struct StoredRecording {
    recording_path: VfsPath,
    raw_path: VfsPath,
    raw: Option<RawEvt3Recording>,
    mcap: Option<McapRecording>,
    piezo: Option<PiezoSpoolWriter>,
    raw_blocks_admitted: u64,
    raw_blocks_written: u64,
    raw_bytes_written: u64,
    mcap_events: u64,
    mcap_triggers: u64,
    mcap_piezo: u64,
    marked_incomplete: Option<String>,
}

struct VfsRecordingStorage {
    vfs: Vfs,
    next_handle: u64,
    recordings: BTreeMap<u64, StoredRecording>,
    spool_samples: u64,
}

fn storage_failure(
    operation: RecordingStorageOperation,
    error: FinalizationError,
) -> RecordingStorageError {
    RecordingStorageError::new(
        operation,
        RecordingStorageFailure::Finalization {
            source: RecordingStorageSourceError::new(error),
        },
    )
}

fn storage_engine_failure(
    operation: RecordingStorageOperation,
    error: StorageError,
) -> RecordingStorageError {
    RecordingStorageError::new(
        operation,
        RecordingStorageFailure::Storage {
            source: RecordingStorageSourceError::new(error),
        },
    )
}

fn recording_storage_cleanup_failure(
    primary: RecordingStorageError,
    cleanup: FinalizationError,
) -> RecordingStorageError {
    let operation = primary.operation();
    let cleanup = storage_failure(operation, cleanup);
    RecordingStorageError::cleanup_failed(primary, cleanup)
}

fn parse_vfs_path(
    value: &str,
    operation: RecordingStorageOperation,
) -> Result<VfsPath, RecordingStorageError> {
    match VfsPath::parse(value) {
        Ok(path) => Ok(path),
        Err(error) => Err(RecordingStorageError::new(
            operation,
            RecordingStorageFailure::InvalidPath {
                path: value.to_owned(),
                source: RecordingStorageSourceError::new(error),
            },
        )),
    }
}

fn stored_recording_mut<'a>(
    recordings: &'a mut BTreeMap<u64, StoredRecording>,
    handle: RecordingStorageHandle,
    operation: RecordingStorageOperation,
) -> Result<&'a mut StoredRecording, RecordingStorageError> {
    match recordings.get_mut(&handle.raw()) {
        Some(record) => Ok(record),
        None => Err(RecordingStorageError::new(
            operation,
            RecordingStorageFailure::UnknownHandle { handle },
        )),
    }
}

fn encode_native_events(events: &[NativeEvent]) -> Vec<u8> {
    let base_t = events.first().map_or(0, |event| event.t_us);
    let mut payload = Vec::with_capacity(16_usize.saturating_add(events.len().saturating_mul(10)));
    payload.extend_from_slice(b"EVB1");
    payload.extend_from_slice(&(events.len() as u32).to_le_bytes());
    payload.extend_from_slice(&base_t.to_le_bytes());
    for event in events {
        let delta = u32::try_from(event.t_us.saturating_sub(base_t)).unwrap_or(u32::MAX);
        payload.extend_from_slice(&delta.to_le_bytes());
        payload.extend_from_slice(&event.x.to_le_bytes());
        payload.extend_from_slice(&event.y.to_le_bytes());
        payload.push(u8::from(event.on));
        payload.push(0);
    }
    payload
}

fn encode_native_triggers(triggers: &[NativeTrigger]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8_usize.saturating_add(triggers.len().saturating_mul(10)));
    payload.extend_from_slice(b"TRG1");
    payload.extend_from_slice(&(triggers.len() as u32).to_le_bytes());
    for trigger in triggers {
        payload.extend_from_slice(&trigger.t_us.to_le_bytes());
        payload.push(trigger.id);
        payload.push(u8::from(trigger.rising));
    }
    payload
}

fn raw_derivation_error(error: RawEvidenceDerivationError) -> RecordingStorageError {
    RecordingStorageError::new(
        RecordingStorageOperation::DeriveMcapFromRaw,
        RecordingStorageFailure::RawDerivation { source: error },
    )
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice = bytes.get(offset..end)?;
    let array: [u8; 2] = match slice.try_into() {
        Ok(value) => value,
        Err(_) => return None,
    };
    Some(u16::from_le_bytes(array))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    let array: [u8; 4] = match slice.try_into() {
        Ok(value) => value,
        Err(_) => return None,
    };
    Some(u32::from_le_bytes(array))
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let slice = bytes.get(offset..end)?;
    let array: [u8; 8] = match slice.try_into() {
        Ok(value) => value,
        Err(_) => return None,
    };
    Some(u64::from_le_bytes(array))
}

struct RawPayloadCursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> RawPayloadCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(length)?;
        let slice = self.bytes.get(self.offset..end)?;
        self.offset = end;
        Some(slice)
    }

    fn read_u8(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }

    fn read_u16(&mut self) -> Option<u16> {
        let slice = self.take(2)?;
        let array: [u8; 2] = match slice.try_into() {
            Ok(value) => value,
            Err(_) => return None,
        };
        Some(u16::from_le_bytes(array))
    }

    fn read_u32(&mut self) -> Option<u32> {
        let slice = self.take(4)?;
        let array: [u8; 4] = match slice.try_into() {
            Ok(value) => value,
            Err(_) => return None,
        };
        Some(u32::from_le_bytes(array))
    }

    fn read_u64(&mut self) -> Option<u64> {
        let slice = self.take(8)?;
        let array: [u8; 8] = match slice.try_into() {
            Ok(value) => value,
            Err(_) => return None,
        };
        Some(u64::from_le_bytes(array))
    }
}

struct DecodedRawBatch {
    sensor_clock_us: u64,
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
}

struct RawDerivedBlock {
    log_time_unix_ns: u64,
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
}

struct DerivedPiezoRecord {
    log_time_unix_ns: u64,
    payload: Vec<u8>,
    samples: u64,
}

fn encode_raw_block_payload(batch: &CapturedBatch) -> Vec<u8> {
    let capacity = RAW_BATCH_HEADER_BYTES
        .saturating_add(batch.events.len().saturating_mul(RAW_EVENT_RECORD_BYTES))
        .saturating_add(
            batch
                .triggers
                .len()
                .saturating_mul(RAW_TRIGGER_RECORD_BYTES),
        );
    let mut bytes = Vec::with_capacity(capacity);
    bytes.extend_from_slice(&RAW_BATCH_MAGIC);
    bytes.extend_from_slice(&batch.sensor_clock_us.to_le_bytes());
    bytes.extend_from_slice(&(batch.events.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(batch.triggers.len() as u32).to_le_bytes());
    for event in &batch.events {
        bytes.extend_from_slice(&event.t_us.to_le_bytes());
        bytes.extend_from_slice(&event.x.to_le_bytes());
        bytes.extend_from_slice(&event.y.to_le_bytes());
        bytes.push(u8::from(event.on));
        bytes.push(0);
    }
    for trigger in &batch.triggers {
        bytes.extend_from_slice(&trigger.t_us.to_le_bytes());
        bytes.push(trigger.id);
        bytes.push(u8::from(trigger.rising));
    }
    bytes
}

fn decode_raw_block_payload(payload: &[u8]) -> Result<DecodedRawBatch, RecordingStorageError> {
    let mut cursor = RawPayloadCursor::new(payload);
    let magic = match cursor.take(4) {
        Some(value) => value,
        None => {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawBlockHeaderTruncated,
            ));
        }
    };
    if magic != &RAW_BATCH_MAGIC[..] {
        return Err(raw_derivation_error(
            RawEvidenceDerivationError::RawBlockMagicMismatch,
        ));
    }
    let sensor_clock_us = match cursor.read_u64() {
        Some(value) => value,
        None => {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawBlockSensorClockMissing,
            ));
        }
    };
    let event_count = match cursor.read_u32() {
        Some(value) => value as usize,
        None => {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawBlockEventCountMissing,
            ));
        }
    };
    let trigger_count = match cursor.read_u32() {
        Some(value) => value as usize,
        None => {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawBlockTriggerCountMissing,
            ));
        }
    };
    let required = event_count
        .checked_mul(RAW_EVENT_RECORD_BYTES)
        .and_then(|bytes| {
            trigger_count
                .checked_mul(RAW_TRIGGER_RECORD_BYTES)
                .and_then(|trigger_bytes| bytes.checked_add(trigger_bytes))
        });
    if required != Some(cursor.remaining()) {
        return Err(raw_derivation_error(
            RawEvidenceDerivationError::RawBlockLengthMismatch,
        ));
    }
    let mut events = Vec::with_capacity(event_count);
    for _ in 0..event_count {
        let t_us = match cursor.read_u64() {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEventTimestampTruncated,
                ));
            }
        };
        let x = match cursor.read_u16() {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEventXTruncated,
                ));
            }
        };
        let y = match cursor.read_u16() {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEventYTruncated,
                ));
            }
        };
        let polarity = match cursor.read_u8() {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEventPolarityTruncated,
                ));
            }
        };
        let padding = match cursor.read_u8() {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEventPaddingTruncated,
                ));
            }
        };
        if polarity > 1 || padding != 0 {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawEventRecordInvalid,
            ));
        }
        events.push(NativeEvent {
            t_us,
            x,
            y,
            on: polarity == 1,
        });
    }
    let mut triggers = Vec::with_capacity(trigger_count);
    for _ in 0..trigger_count {
        let t_us = match cursor.read_u64() {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawTriggerTimestampTruncated,
                ));
            }
        };
        let id = match cursor.read_u8() {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawTriggerIdTruncated,
                ));
            }
        };
        let rising = match cursor.read_u8() {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawTriggerPolarityTruncated,
                ));
            }
        };
        if rising > 1 {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawTriggerRecordInvalid,
            ));
        }
        triggers.push(NativeTrigger {
            t_us,
            id,
            rising: rising == 1,
        });
    }
    if cursor.remaining() != 0 {
        return Err(raw_derivation_error(
            RawEvidenceDerivationError::RawBlockTrailingBytes,
        ));
    }
    Ok(DecodedRawBatch {
        sensor_clock_us,
        events,
        triggers,
    })
}

fn parse_raw_evidence(bytes: &[u8]) -> Result<Vec<RawDerivedBlock>, RecordingStorageError> {
    if bytes.len() < RAW_FILE_HEADER_BYTES {
        return Err(raw_derivation_error(
            RawEvidenceDerivationError::RawEvidenceHeaderTruncated,
        ));
    }
    let magic = match bytes.get(0..8) {
        Some(value) => value,
        None => {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawEvidenceMagicMissing,
            ));
        }
    };
    if magic != &RAW_FILE_MAGIC[..] {
        return Err(raw_derivation_error(
            RawEvidenceDerivationError::RawEvidenceMagicMismatch,
        ));
    }
    let name_len = match read_u16_le(bytes, 52) {
        Some(value) => value as usize,
        None => {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawEvidenceSourceNameLengthMissing,
            ));
        }
    };
    let serial_len = match read_u16_le(bytes, 54) {
        Some(value) => value as usize,
        None => {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawEvidenceSourceSerialLengthMissing,
            ));
        }
    };
    let manifest_len = match read_u32_le(bytes, 56) {
        Some(value) => value as usize,
        None => {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawEvidenceManifestLengthMissing,
            ));
        }
    };
    let header_len = RAW_FILE_HEADER_BYTES
        .checked_add(name_len)
        .and_then(|length| length.checked_add(serial_len))
        .and_then(|length| length.checked_add(manifest_len))
        .ok_or_else(|| {
            raw_derivation_error(RawEvidenceDerivationError::RawEvidenceHeaderLengthOverflow)
        })?;
    let end = bytes
        .len()
        .checked_sub(RAW_COMPLETION_RECORD_BYTES)
        .ok_or_else(|| {
            raw_derivation_error(RawEvidenceDerivationError::RawEvidenceCompletionMissing)
        })?;
    if header_len > end {
        return Err(raw_derivation_error(
            RawEvidenceDerivationError::RawEvidenceHeaderExceedsBlocks,
        ));
    }
    let mut offset = header_len;
    let mut blocks = Vec::new();
    let mut expected_sequence = 0_u64;
    let mut last_monotonic_ns: Option<u64> = None;
    let mut last_sensor_clock_us: Option<u64> = None;
    while offset < end {
        let header_end = offset
            .checked_add(RAW_RECORD_HEADER_BYTES)
            .ok_or_else(|| {
                raw_derivation_error(RawEvidenceDerivationError::RawEvidenceRecordOffsetOverflow)
            })?;
        if header_end > end {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawEvidenceRecordHeaderTruncated,
            ));
        }
        let record_header = match bytes.get(offset..header_end) {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEvidenceRecordHeaderMissing,
                ));
            }
        };
        let record_magic = match record_header.get(0..4) {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEvidenceRecordHeaderTruncated,
                ));
            }
        };
        let kind = match read_u16_le(record_header, 4) {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEvidenceRecordHeaderTruncated,
                ));
            }
        };
        let flags = match read_u16_le(record_header, 6) {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEvidenceRecordHeaderTruncated,
                ));
            }
        };
        if flags != 0 {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawEvidenceRecordFlagsNonzero,
            ));
        }
        let body_len = match read_u32_le(record_header, 8) {
            Some(value) => value as usize,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEvidenceRecordHeaderTruncated,
                ));
            }
        };
        let stored_crc = match read_u32_le(record_header, 12) {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEvidenceRecordHeaderTruncated,
                ));
            }
        };
        let body_start = header_end;
        let body_end = body_start.checked_add(body_len).ok_or_else(|| {
            raw_derivation_error(RawEvidenceDerivationError::RawEvidenceBodyLengthOverflow)
        })?;
        let trailer_end = body_end
            .checked_add(RAW_RECORD_TRAILER_BYTES)
            .ok_or_else(|| {
                raw_derivation_error(RawEvidenceDerivationError::RawEvidenceTrailerLengthOverflow)
            })?;
        if trailer_end > end {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawEvidenceRecordBodyTruncated,
            ));
        }
        let body = match bytes.get(body_start..body_end) {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEvidenceRecordBodyMissing,
                ));
            }
        };
        let trailer = match bytes.get(body_end..trailer_end) {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawEvidenceRecordTrailerMissing,
                ));
            }
        };
        if trailer != &RAW_RECORD_TRAILER_MAGIC[..] {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawEvidenceRecordTrailerMismatch,
            ));
        }
        if record_magic == &RAW_BLOCK_MAGIC[..] && kind == RAW_RECORD_KIND_BLOCK {
            if body.len() < RAW_BLOCK_BODY_BYTES {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawBlockBodyTruncated,
                ));
            }
            let mut crc = Crc32::new();
            crc.update(body);
            if crc.finish() != stored_crc {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawBlockChecksumMismatch,
                ));
            }
            let sequence = match read_u64_le(body, 0) {
                Some(value) => value,
                None => {
                    return Err(raw_derivation_error(
                        RawEvidenceDerivationError::RawBlockSequenceMissing,
                    ));
                }
            };
            let receipt_unix_ns = match read_u64_le(body, 8) {
                Some(value) => value,
                None => {
                    return Err(raw_derivation_error(
                        RawEvidenceDerivationError::RawBlockReceiptTimeMissing,
                    ));
                }
            };
            let receipt_monotonic_ns = match read_u64_le(body, 16) {
                Some(value) => value,
                None => {
                    return Err(raw_derivation_error(
                        RawEvidenceDerivationError::RawBlockMonotonicTimeMissing,
                    ));
                }
            };
            let payload_len = match read_u32_le(body, 24) {
                Some(value) => value as usize,
                None => {
                    return Err(raw_derivation_error(
                        RawEvidenceDerivationError::RawBlockPayloadLengthMissing,
                    ));
                }
            };
            let reserved = match read_u32_le(body, 28) {
                Some(value) => value,
                None => {
                    return Err(raw_derivation_error(
                        RawEvidenceDerivationError::RawBlockReservedMissing,
                    ));
                }
            };
            if reserved != 0 || payload_len != body.len().saturating_sub(RAW_BLOCK_BODY_BYTES) {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawBlockMetadataInvalid,
                ));
            }
            if sequence != expected_sequence {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawBlockSequenceMismatch,
                ));
            }
            if receipt_unix_ns == 0 {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawBlockReceiptTimeZero,
                ));
            }
            if let Some(previous) = last_monotonic_ns
                && receipt_monotonic_ns < previous
            {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawBlockReceiptTimeRegressed,
                ));
            }
            let payload = match body.get(RAW_BLOCK_BODY_BYTES..) {
                Some(value) => value,
                None => {
                    return Err(raw_derivation_error(
                        RawEvidenceDerivationError::RawBlockPayloadMissing,
                    ));
                }
            };
            let decoded = decode_raw_block_payload(payload)?;
            if let Some(previous) = last_sensor_clock_us
                && decoded.sensor_clock_us < previous
            {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawBlockSensorClockRegressed,
                ));
            }
            last_monotonic_ns = Some(receipt_monotonic_ns);
            last_sensor_clock_us = Some(decoded.sensor_clock_us);
            expected_sequence = expected_sequence.saturating_add(1);
            blocks.push(RawDerivedBlock {
                log_time_unix_ns: receipt_unix_ns,
                events: decoded.events,
                triggers: decoded.triggers,
            });
        } else if record_magic == &RAW_RECORD_ATTACHMENT_MAGIC[..]
            && kind == RAW_RECORD_KIND_ATTACHMENT
        {
            let mut crc = Crc32::new();
            crc.update(body);
            if crc.finish() != stored_crc {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::RawAttachmentChecksumMismatch,
                ));
            }
        } else {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::RawRecordKindUnsupported,
            ));
        }
        offset = trailer_end;
    }
    if offset != end {
        return Err(raw_derivation_error(
            RawEvidenceDerivationError::RawEvidenceBlockTrailingBytes,
        ));
    }
    Ok(blocks)
}

fn parse_piezo_spool_for_derivation(
    bytes: &[u8],
) -> Result<Vec<DerivedPiezoRecord>, RecordingStorageError> {
    let mut offset = 0_usize;
    let mut records = Vec::new();
    while offset < bytes.len() {
        let length = match read_u32_le(bytes, offset) {
            Some(value) => value as usize,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::PiezoSpoolHeaderTruncated,
                ));
            }
        };
        let payload_start = offset.checked_add(4).ok_or_else(|| {
            raw_derivation_error(RawEvidenceDerivationError::PiezoSpoolOffsetOverflow)
        })?;
        let payload_end = payload_start.checked_add(length).ok_or_else(|| {
            raw_derivation_error(RawEvidenceDerivationError::PiezoSpoolPayloadLengthOverflow)
        })?;
        let payload = match bytes.get(payload_start..payload_end) {
            Some(value) => value,
            None => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::PiezoSpoolPayloadTruncated,
                ));
            }
        };
        let batch = match decode_piezo_batch(payload) {
            Ok(value) => value,
            Err(_) => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::PiezoSpoolPayloadInvalid,
                ));
            }
        };
        let samples = batch.samples.len() as u64;
        let log_time_unix_ns = EPOCH_UNIX_BASE_NS.saturating_add(
            batch
                .samples
                .first()
                .map_or(0, |sample| sample.host_mono_ns),
        );
        records.push(DerivedPiezoRecord {
            log_time_unix_ns,
            payload: payload.to_vec(),
            samples,
        });
        offset = payload_end;
    }
    Ok(records)
}

fn build_derived_mcap(
    blocks: &[RawDerivedBlock],
    piezo: &[DerivedPiezoRecord],
) -> Result<(Vec<u8>, McapStorageReceipt), RecordingStorageError> {
    let mut bytes = encode_mcap_header();
    let mut events_written = 0_u64;
    let mut triggers_written = 0_u64;
    let mut piezo_samples_written = 0_u64;
    for block in blocks {
        if !block.events.is_empty() {
            let payload = encode_native_events(&block.events);
            let record =
                match encode_mcap_record(McapChannel::Events, block.log_time_unix_ns, &payload) {
                    Ok(record) => record,
                    Err(_) => {
                        return Err(raw_derivation_error(
                            RawEvidenceDerivationError::DerivedMcapEventEncode,
                        ));
                    }
                };
            bytes.extend_from_slice(&record);
            events_written = events_written.saturating_add(block.events.len() as u64);
        }
        if !block.triggers.is_empty() {
            let payload = encode_native_triggers(&block.triggers);
            let record =
                match encode_mcap_record(McapChannel::Triggers, block.log_time_unix_ns, &payload) {
                    Ok(record) => record,
                    Err(_) => {
                        return Err(raw_derivation_error(
                            RawEvidenceDerivationError::DerivedMcapTriggerEncode,
                        ));
                    }
                };
            bytes.extend_from_slice(&record);
            triggers_written = triggers_written.saturating_add(block.triggers.len() as u64);
        }
    }
    for record in piezo {
        if record.samples == 0 {
            continue;
        }
        let mcap_record = match encode_mcap_record(
            McapChannel::Piezo,
            record.log_time_unix_ns,
            &record.payload,
        ) {
            Ok(value) => value,
            Err(_) => {
                return Err(raw_derivation_error(
                    RawEvidenceDerivationError::DerivedMcapPiezoEncode,
                ));
            }
        };
        bytes.extend_from_slice(&mcap_record);
        piezo_samples_written = piezo_samples_written.saturating_add(record.samples);
    }
    bytes.extend_from_slice(&encode_mcap_footer());
    let bytes_written = bytes.len() as u64;
    Ok((
        bytes,
        McapStorageReceipt {
            events_written,
            triggers_written,
            piezo_samples_written,
            bytes_written,
        },
    ))
}

fn write_derived_mcap(
    vfs: &mut Vfs,
    destination: &VfsPath,
    bytes: &[u8],
) -> Result<(), RecordingStorageError> {
    let (mut reservation, handle) = match DerivedMcapReservation::reserve(vfs, destination) {
        Ok(value) => value,
        Err(error) => {
            return Err(storage_failure(
                RecordingStorageOperation::DeriveMcapFromRaw,
                error,
            ));
        }
    };
    let write_result = vfs.write_all(handle, bytes);
    let flush_result = if write_result.is_ok() {
        vfs.flush(handle)
    } else {
        Ok(())
    };
    let sync_result = if write_result.is_ok() && flush_result.is_ok() {
        vfs.sync_file(handle)
    } else {
        Ok(())
    };
    let close_result = vfs.close(handle);
    let first_error = match write_result {
        Err(error) => Some(error),
        Ok(()) => match flush_result {
            Err(error) => Some(error),
            Ok(()) => match sync_result {
                Err(error) => Some(error),
                Ok(()) => close_result.err(),
            },
        },
    };
    if let Some(error) = first_error {
        let primary = storage_engine_failure(RecordingStorageOperation::DeriveMcapFromRaw, error);
        return match reservation.release(vfs) {
            Ok(()) => Err(primary),
            Err(cleanup_error) => Err(recording_storage_cleanup_failure(primary, cleanup_error)),
        };
    }
    if let Err(error) = validate_mcap_path(vfs, destination) {
        let primary = storage_failure(RecordingStorageOperation::DeriveMcapFromRaw, error);
        return match reservation.release(vfs) {
            Ok(()) => Err(primary),
            Err(cleanup_error) => Err(recording_storage_cleanup_failure(primary, cleanup_error)),
        };
    }
    if let Err(error) = reservation.commit(vfs) {
        let primary = storage_failure(RecordingStorageOperation::DeriveMcapFromRaw, error);
        return match reservation.release(vfs) {
            Ok(()) => Err(primary),
            Err(cleanup_error) => Err(recording_storage_cleanup_failure(primary, cleanup_error)),
        };
    }
    if let Err(error) = reservation.release(vfs) {
        return Err(storage_failure(
            RecordingStorageOperation::DeriveMcapFromRaw,
            error,
        ));
    }
    Ok(())
}

impl VfsRecordingStorage {
    fn new() -> Result<Self, StorageLimitsError> {
        let vfs = Vfs::new(StorageLimits::default())?;
        Ok(Self {
            vfs,
            next_handle: 1,
            recordings: BTreeMap::new(),
            spool_samples: 0,
        })
    }

    fn inject_vfs_fault(
        &mut self,
        operation: VfsOperation,
        path: Option<&str>,
        occurrence: u32,
        outcome: FaultOutcome,
    ) -> Result<(), SimulationError> {
        let path =
            match path {
                Some(value) => Some(VfsPath::parse(value).map_err(|source| {
                    SimulationError::InvariantSource {
                        code: 301,
                        source: SimulationCause::Path(source),
                    }
                })?),
                None => None,
            };
        let rule = FaultRule {
            trigger: FaultTrigger::Operation {
                operation,
                path,
                occurrence,
            },
            outcome,
        };
        let plan =
            FaultPlan::new(vec![rule]).map_err(|source| SimulationError::InvariantSource {
                code: 302,
                source: SimulationCause::FaultPlan(source),
            })?;
        self.vfs.set_fault_plan(plan);
        Ok(())
    }

    fn clear_vfs_faults(&mut self) {
        self.vfs.set_fault_plan(FaultPlan::empty());
    }

    fn verify_artifacts(
        &self,
        raw_complete: bool,
        derived_complete: bool,
    ) -> Result<(), SimulationError> {
        self.vfs
            .verify_invariants()
            .map_err(|source| SimulationError::InvariantSource {
                code: 251,
                source: SimulationCause::StorageInvariant(source),
            })?;
        let Some((_, record)) = self.recordings.iter().next() else {
            return Ok(());
        };
        if raw_complete {
            crate::storage::validate_raw_path(&self.vfs, &record.raw_path).map_err(|source| {
                SimulationError::InvariantSource {
                    code: 252,
                    source: SimulationCause::Finalization(source),
                }
            })?;
        }
        if derived_complete {
            crate::storage::validate_mcap_path(&self.vfs, &record.recording_path).map_err(
                |source| SimulationError::InvariantSource {
                    code: 253,
                    source: SimulationCause::Finalization(source),
                },
            )?;
        }
        Ok(())
    }

    fn artifact_health(&self) -> (bool, bool, u64) {
        let Some((_, record)) = self.recordings.iter().next() else {
            return (false, false, 0);
        };
        let raw_durable = self.vfs.durable_path_reachable(&record.raw_path)
            && validate_raw_path(&self.vfs, &record.raw_path).is_ok();
        let derived_durable = self.vfs.durable_path_reachable(&record.recording_path)
            && validate_mcap_path(&self.vfs, &record.recording_path).is_ok();
        let markers_present = match crate::storage::recording_marker_paths(&record.recording_path) {
            Ok(paths) => {
                let marker = u64::from(self.vfs.symlink_metadata(&paths.marker).is_ok());
                let recovery = u64::from(self.vfs.symlink_metadata(&paths.recovery).is_ok());
                marker.saturating_add(recovery)
            }
            Err(_) => 1,
        };
        (raw_durable, derived_durable, markers_present)
    }

    fn derive_from_raw_artifacts(
        &mut self,
        handle: RecordingStorageHandle,
        completed_unix_ns: u64,
    ) -> Result<McapStorageReceipt, RecordingStorageError> {
        if completed_unix_ns == 0 {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::CompletionTimestampZero,
            ));
        }
        let (recording_path, raw_path) = match self.recordings.get(&handle.raw()) {
            Some(record) => {
                if record.mcap.is_some() {
                    return Err(raw_derivation_error(
                        RawEvidenceDerivationError::McapStillOpen,
                    ));
                }
                (record.recording_path.clone(), record.raw_path.clone())
            }
            None => {
                return Err(RecordingStorageError::new(
                    RecordingStorageOperation::DeriveMcapFromRaw,
                    RecordingStorageFailure::UnknownHandle { handle },
                ));
            }
        };
        if let Err(error) = validate_raw_path(&self.vfs, &raw_path) {
            return Err(storage_failure(
                RecordingStorageOperation::DeriveMcapFromRaw,
                error,
            ));
        }
        let raw_bytes = match self.vfs.file_bytes(&raw_path) {
            Ok(bytes) => bytes.to_vec(),
            Err(error) => {
                return Err(storage_engine_failure(
                    RecordingStorageOperation::DeriveMcapFromRaw,
                    error,
                ));
            }
        };
        let blocks = parse_raw_evidence(&raw_bytes)?;
        let piezo_path = match piezo_spool_path(&recording_path) {
            Ok(path) => path,
            Err(error) => {
                return Err(storage_failure(
                    RecordingStorageOperation::DeriveMcapFromRaw,
                    error,
                ));
            }
        };
        let piezo_bytes = match self.vfs.file_bytes(&piezo_path) {
            Ok(bytes) => bytes.to_vec(),
            Err(error) => {
                return Err(storage_engine_failure(
                    RecordingStorageOperation::DeriveMcapFromRaw,
                    error,
                ));
            }
        };
        let piezo_records = parse_piezo_spool_for_derivation(&piezo_bytes)?;
        let (mcap_bytes, receipt) = build_derived_mcap(&blocks, &piezo_records)?;
        write_derived_mcap(&mut self.vfs, &recording_path, &mcap_bytes)?;
        match self.recordings.get_mut(&handle.raw()) {
            Some(record) => {
                record.mcap_events = receipt.events_written;
                record.mcap_triggers = receipt.triggers_written;
                record.mcap_piezo = receipt.piezo_samples_written;
                record.marked_incomplete = None;
            }
            None => {
                return Err(RecordingStorageError::new(
                    RecordingStorageOperation::DeriveMcapFromRaw,
                    RecordingStorageFailure::UnknownHandle { handle },
                ));
            }
        }
        Ok(receipt)
    }
}

impl RecordingStorage for VfsRecordingStorage {
    fn create_recording(
        &mut self,
        request: &RecordingStorageRequest,
    ) -> Result<RecordingStorageHandle, RecordingStorageError> {
        let recording_path = parse_vfs_path(
            &request.recording_path,
            RecordingStorageOperation::CreateRecording,
        )?;
        let raw_path = match crate::storage::raw_evidence_path(&recording_path) {
            Ok(path) => path,
            Err(error) => {
                return Err(storage_failure(
                    RecordingStorageOperation::CreateRecording,
                    error,
                ));
            }
        };
        if request.raw_path != raw_path.as_str() {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::CreateRecording,
                RecordingStorageFailure::RawPathMismatch {
                    expected: raw_path.as_str().to_owned(),
                    actual: request.raw_path.clone(),
                },
            ));
        }
        let raw = match RawEvt3Recording::create(
            &mut self.vfs,
            &recording_path,
            EPOCH_UNIX_BASE_NS,
            request.info.width,
            request.info.height,
        ) {
            Ok(raw) => raw,
            Err(error) => {
                return Err(storage_failure(
                    RecordingStorageOperation::CreateRecording,
                    error,
                ));
            }
        };
        let mcap = match McapRecording::create(&mut self.vfs, &recording_path) {
            Ok(mcap) => mcap,
            Err(error) => {
                let primary =
                    storage_failure(RecordingStorageOperation::CreateRecording, error);
                return match raw.finish(&mut self.vfs, 0) {
                    Ok(_) => Err(primary),
                    Err(cleanup_error)
                        if cleanup_error.kind == FinalizationErrorKind::PreconditionFailed
                            && cleanup_error.cleanup_error.is_none() =>
                    {
                        Err(primary)
                    }
                    Err(cleanup_error) => {
                        Err(recording_storage_cleanup_failure(primary, cleanup_error))
                    }
                };
            }
        };
        let handle = RecordingStorageHandle::new(self.next_handle);
        self.next_handle = self.next_handle.saturating_add(1);
        self.recordings.insert(
            handle.raw(),
            StoredRecording {
                recording_path,
                raw_path,
                raw: Some(raw),
                mcap: Some(mcap),
                piezo: None,
                raw_blocks_admitted: 0,
                raw_blocks_written: 0,
                raw_bytes_written: 0,
                mcap_events: 0,
                mcap_triggers: 0,
                mcap_piezo: 0,
                marked_incomplete: None,
            },
        );
        Ok(handle)
    }

    fn admit_raw_block(
        &mut self,
        handle: RecordingStorageHandle,
        receipt: RawBlockReceipt,
        bytes: &[u8],
    ) -> Result<(), RecordingStorageError> {
        let Self {
            vfs, recordings, ..
        } = self;
        let record = stored_recording_mut(
            recordings,
            handle,
            RecordingStorageOperation::AdmitRawBlock,
        )?;
        let Some(raw) = record.raw.as_mut() else {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::AdmitRawBlock,
                RecordingStorageFailure::RawRecordingFinalized,
            ));
        };
        let result = raw.admit_block(vfs, receipt.unix_ns, receipt.monotonic_ns, bytes);
        match result {
            Ok(_) => {
                record.raw_blocks_admitted = record.raw_blocks_admitted.saturating_add(1);
                record.raw_blocks_written = record.raw_blocks_written.saturating_add(1);
                record.raw_bytes_written =
                    record.raw_bytes_written.saturating_add(bytes.len() as u64);
                Ok(())
            }
            Err(error) => Err(storage_failure(
                RecordingStorageOperation::AdmitRawBlock,
                error,
            )),
        }
    }

    fn finish_raw(
        &mut self,
        handle: RecordingStorageHandle,
        abort: Option<RawStorageAbort>,
        completed_unix_ns: u64,
    ) -> RawStorageReceipt {
        let Self {
            vfs, recordings, ..
        } = self;
        let record = match stored_recording_mut(
            recordings,
            handle,
            RecordingStorageOperation::FinishRaw,
        ) {
            Ok(record) => record,
            Err(error) => {
                return RawStorageReceipt {
                    complete: false,
                    blocks_admitted: 0,
                    blocks_written: 0,
                    bytes_written: 0,
                    failure: Some(error),
                };
            }
        };
        let Some(raw) = record.raw.take() else {
            return RawStorageReceipt {
                complete: false,
                blocks_admitted: record.raw_blocks_admitted,
                blocks_written: record.raw_blocks_written,
                bytes_written: record.raw_bytes_written,
                failure: Some(RecordingStorageError::new(
                    RecordingStorageOperation::FinishRaw,
                    RecordingStorageFailure::RawRecordingFinalized,
                )),
            };
        };
        let result = raw.finish(vfs, completed_unix_ns);
        if let Some(abort_reason) = abort {
            let failure = match result {
                Ok(_) => RecordingStorageError::new(
                    RecordingStorageOperation::FinishRaw,
                    RecordingStorageFailure::RawRecordingAborted {
                        abort: abort_reason,
                    },
                ),
                Err(error) => storage_failure(RecordingStorageOperation::FinishRaw, error),
            };
            return RawStorageReceipt {
                complete: false,
                blocks_admitted: record.raw_blocks_admitted,
                blocks_written: record.raw_blocks_written,
                bytes_written: record.raw_bytes_written,
                failure: Some(failure),
            };
        }
        match result {
            Ok(receipt) => {
                record.raw_blocks_written = receipt.blocks_written;
                record.raw_bytes_written = receipt.payload_bytes;
                RawStorageReceipt {
                    complete: true,
                    blocks_admitted: record.raw_blocks_admitted,
                    blocks_written: receipt.blocks_written,
                    bytes_written: receipt.payload_bytes,
                    failure: None,
                }
            }
            Err(error) => RawStorageReceipt {
                complete: false,
                blocks_admitted: record.raw_blocks_admitted,
                blocks_written: record.raw_blocks_written,
                bytes_written: record.raw_bytes_written,
                failure: Some(storage_failure(
                    RecordingStorageOperation::FinishRaw,
                    error,
                )),
            },
        }
    }

    fn submit_mcap_batch(
        &mut self,
        handle: RecordingStorageHandle,
        batch: &CapturedBatch,
        log_time_unix_ns: u64,
    ) -> Result<(), RecordingStorageError> {
        let Self {
            vfs, recordings, ..
        } = self;
        let record = stored_recording_mut(
            recordings,
            handle,
            RecordingStorageOperation::SubmitMcapBatch,
        )?;
        if !batch.events.is_empty() {
            let payload = encode_native_events(&batch.events);
            let append = match record.mcap.as_mut() {
                Some(mcap) => {
                    mcap.append_record(vfs, McapChannel::Events, log_time_unix_ns, &payload)
                }
                None => {
                    return Err(RecordingStorageError::new(
                        RecordingStorageOperation::SubmitMcapBatch,
                        RecordingStorageFailure::McapNotOpen,
                    ));
                }
            };
            match append {
                Ok(()) => {
                    record.mcap_events =
                        record.mcap_events.saturating_add(batch.events.len() as u64);
                }
                Err(error) => {
                    return Err(storage_failure(
                        RecordingStorageOperation::SubmitMcapBatch,
                        error,
                    ));
                }
            }
        }
        if !batch.triggers.is_empty() {
            let payload = encode_native_triggers(&batch.triggers);
            let append = match record.mcap.as_mut() {
                Some(mcap) => {
                    mcap.append_record(vfs, McapChannel::Triggers, log_time_unix_ns, &payload)
                }
                None => {
                    return Err(RecordingStorageError::new(
                        RecordingStorageOperation::SubmitMcapBatch,
                        RecordingStorageFailure::McapNotOpen,
                    ));
                }
            };
            match append {
                Ok(()) => {
                    record.mcap_triggers = record
                        .mcap_triggers
                        .saturating_add(batch.triggers.len() as u64);
                }
                Err(error) => {
                    return Err(storage_failure(
                        RecordingStorageOperation::SubmitMcapBatch,
                        error,
                    ));
                }
            }
        }
        Ok(())
    }

    fn submit_mcap_piezo(
        &mut self,
        handle: RecordingStorageHandle,
        batch: &PiezoBatch,
        log_time_unix_ns: u64,
    ) -> Result<(), RecordingStorageError> {
        if batch.samples.is_empty() {
            return Ok(());
        }
        let payload = match encode_piezo_batch(batch) {
            Ok(payload) => payload,
            Err(error) => {
                return Err(RecordingStorageError::new(
                    RecordingStorageOperation::SubmitMcapPiezo,
                    RecordingStorageFailure::PiezoEncoding { source: error },
                ));
            }
        };
        let Self {
            vfs, recordings, ..
        } = self;
        let record = stored_recording_mut(
            recordings,
            handle,
            RecordingStorageOperation::SubmitMcapPiezo,
        )?;
        let append = match record.mcap.as_mut() {
            Some(mcap) => mcap.append_record(vfs, McapChannel::Piezo, log_time_unix_ns, &payload),
            None => {
                return Err(RecordingStorageError::new(
                    RecordingStorageOperation::SubmitMcapPiezo,
                    RecordingStorageFailure::McapNotOpen,
                ));
            }
        };
        match append {
            Ok(()) => {
                record.mcap_piezo = record.mcap_piezo.saturating_add(batch.samples.len() as u64);
                Ok(())
            }
            Err(error) => Err(storage_failure(
                RecordingStorageOperation::SubmitMcapPiezo,
                error,
            )),
        }
    }

    fn mark_mcap_incomplete(
        &mut self,
        handle: RecordingStorageHandle,
        reason: &str,
    ) -> Result<(), RecordingStorageError> {
        let record = stored_recording_mut(
            &mut self.recordings,
            handle,
            RecordingStorageOperation::MarkMcapIncomplete,
        )?;
        record.marked_incomplete = Some(reason.to_owned());
        Ok(())
    }

    fn abandon_mcap(
        &mut self,
        handle: RecordingStorageHandle,
        _reason: &str,
    ) -> Result<(), RecordingStorageError> {
        let Self {
            vfs, recordings, ..
        } = self;
        let record = stored_recording_mut(
            recordings,
            handle,
            RecordingStorageOperation::AbandonMcap,
        )?;
        let Some(mcap) = record.mcap.take() else {
            return Ok(());
        };
        match mcap.discard(vfs) {
            Ok(()) => Ok(()),
            Err(error) => Err(storage_failure(
                RecordingStorageOperation::AbandonMcap,
                error,
            )),
        }
    }

    fn finish_mcap(
        &mut self,
        handle: RecordingStorageHandle,
        completed_unix_ns: u64,
    ) -> Result<McapStorageReceipt, RecordingStorageError> {
        let Self {
            vfs, recordings, ..
        } = self;
        let record = stored_recording_mut(
            recordings,
            handle,
            RecordingStorageOperation::FinishMcap,
        )?;
        if let Some(reason) = record.marked_incomplete.clone() {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::FinishMcap,
                RecordingStorageFailure::McapMarkedIncomplete { reason },
            ));
        }
        let result = match record.mcap.as_mut() {
            Some(mcap) => mcap.finalize(vfs, completed_unix_ns),
            None => {
                return Err(RecordingStorageError::new(
                    RecordingStorageOperation::FinishMcap,
                    RecordingStorageFailure::McapNotOpen,
                ));
            }
        };
        match result {
            Ok(receipt) => Ok(McapStorageReceipt {
                events_written: record.mcap_events,
                triggers_written: record.mcap_triggers,
                piezo_samples_written: record.mcap_piezo,
                bytes_written: receipt.bytes_written,
            }),
            Err(error) => Err(storage_failure(
                RecordingStorageOperation::FinishMcap,
                error,
            )),
        }
    }

    fn open_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError> {
        let Self {
            vfs, recordings, ..
        } = self;
        let record = stored_recording_mut(
            recordings,
            handle,
            RecordingStorageOperation::OpenPiezoSpool,
        )?;
        if record.piezo.is_some() {
            return Ok(());
        }
        let writer = match PiezoSpoolWriter::create_new(vfs, &record.recording_path) {
            Ok(writer) => writer,
            Err(error) => {
                return Err(storage_failure(
                    RecordingStorageOperation::OpenPiezoSpool,
                    error,
                ));
            }
        };
        record.piezo = Some(writer);
        Ok(())
    }

    fn append_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
        batch: &PiezoBatch,
    ) -> Result<(), RecordingStorageError> {
        let samples: Vec<StoragePiezoSample> = batch
            .samples
            .iter()
            .map(|sample| StoragePiezoSample {
                device_us: sample.device_us,
                raw: sample.raw,
                host_mono_ns: sample.host_mono_ns,
            })
            .collect();
        let Self {
            vfs,
            recordings,
            spool_samples,
            ..
        } = self;
        let record = stored_recording_mut(
            recordings,
            handle,
            RecordingStorageOperation::AppendPiezoSpool,
        )?;
        let append = match record.piezo.as_mut() {
            Some(writer) => writer.append_batch(vfs, &samples),
            None => {
                return Err(RecordingStorageError::new(
                    RecordingStorageOperation::AppendPiezoSpool,
                    RecordingStorageFailure::PiezoSpoolNotOpen,
                ));
            }
        };
        match append {
            Ok(()) => {
                *spool_samples = (*spool_samples).saturating_add(batch.samples.len() as u64);
                Ok(())
            }
            Err(error) => Err(storage_failure(
                RecordingStorageOperation::AppendPiezoSpool,
                error,
            )),
        }
    }

    fn finish_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError> {
        let Self {
            vfs, recordings, ..
        } = self;
        let record = stored_recording_mut(
            recordings,
            handle,
            RecordingStorageOperation::FinishPiezoSpool,
        )?;
        let Some(writer) = record.piezo.take() else {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::FinishPiezoSpool,
                RecordingStorageFailure::PiezoSpoolNotOpen,
            ));
        };
        match writer.finish(vfs) {
            Ok(_) => Ok(()),
            Err(error) => Err(storage_failure(
                RecordingStorageOperation::FinishPiezoSpool,
                error,
            )),
        }
    }

    fn preserve_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError> {
        let Self {
            vfs, recordings, ..
        } = self;
        let record = stored_recording_mut(
            recordings,
            handle,
            RecordingStorageOperation::PreservePiezoSpool,
        )?;
        match record.piezo.take() {
            Some(writer) => writer.preserve(vfs).map_err(|error| {
                storage_failure(RecordingStorageOperation::PreservePiezoSpool, error)
            }),
            None => Ok(()),
        }
    }

    fn discard_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError> {
        let Self {
            vfs, recordings, ..
        } = self;
        let record = stored_recording_mut(
            recordings,
            handle,
            RecordingStorageOperation::DiscardPiezoSpool,
        )?;
        match record.piezo.take() {
            Some(writer) => writer.discard(vfs).map_err(|error| {
                storage_failure(RecordingStorageOperation::DiscardPiezoSpool, error)
            }),
            None => Ok(()),
        }
    }

    fn derive_mcap_from_raw(
        &mut self,
        handle: RecordingStorageHandle,
        completed_unix_ns: u64,
    ) -> Result<McapStorageReceipt, RecordingStorageError> {
        self.derive_from_raw_artifacts(handle, completed_unix_ns)
    }

    fn remove_piezo_spool(&mut self, recording_path: &str) -> Result<(), RecordingStorageError> {
        let path = parse_vfs_path(
            recording_path,
            RecordingStorageOperation::RemovePiezoSpool,
        )?;
        crate::storage::remove_piezo_spool(&mut self.vfs, &path).map_err(|error| {
            storage_failure(RecordingStorageOperation::RemovePiezoSpool, error)
        })
    }

    fn discard_incomplete_output(
        &mut self,
        recording_path: &str,
    ) -> Result<(), RecordingStorageError> {
        let path = parse_vfs_path(
            recording_path,
            RecordingStorageOperation::DiscardIncompleteOutput,
        )?;
        match RecordingMarker::discard_incomplete_output(&mut self.vfs, &path) {
            Ok(()) => Ok(()),
            Err(error) => Err(storage_failure(
                RecordingStorageOperation::DiscardIncompleteOutput,
                error,
            )),
        }
    }

    fn artifact_bytes(&self, handle: RecordingStorageHandle) -> Option<Vec<u8>> {
        let record = self.recordings.get(&handle.raw())?;
        if let Ok(bytes) = self.vfs.file_bytes(&record.recording_path) {
            return Some(bytes.to_vec());
        }
        if let Ok(bytes) = self.vfs.file_bytes(&record.raw_path) {
            return Some(bytes.to_vec());
        }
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
    enumerator: SimCameraDeviceEnumerator,
    catalog: CameraCatalog,
    camera_runtime: SimCameraRuntime,
    camera_decoder: SimCameraDecoder,
    reconciler: CameraReconciler,
    camera: CameraSessionCore,
    camera_open: bool,
    camera_opens: u64,
    camera_reconnects: u64,
    camera_retries: u64,
    camera_topology_closes: u64,
    camera_ambiguities: u64,
    camera_ambiguity_resolutions: u64,
    camera_ambiguity_rejections: u64,
    camera_stale_probes_rejected: u64,
    camera_retry_deadline_noops: u64,
    camera_retry_backoff_ns: u64,
    retry_attempt: u32,
    pending_retry_fault: Option<AcquisitionFault>,
    config: CameraConfigurationRuntime,
    config_readbacks: u64,
    session_reopens: u64,
    core: Option<AcquisitionCore>,
    preview: Option<PreviewPipeline<SimPreviewRenderer>>,
    storage: Option<VfsRecordingStorage>,
    storage_handle: Option<RecordingStorageHandle>,
    epoch: Option<RecordEpoch>,
    epoch_sequence: u64,
    piezo_machine: PiezoMachine,
    piezo_link: SimPiezoLink,
    piezo_clock: SimReaderClock,
    piezo_waiter: SimReaderWaiter,
    piezo_connected: bool,
    next_piezo_tick: u32,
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
    faults_recovered: u64,
    hold_rerun_consumer: bool,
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
        let catalog = CameraCatalog::new(
            PROVIDER,
            vec![(
                CameraModelId::new("prophesee_evk4"),
                default_evk4_capabilities(),
            )],
        );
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
            enumerator: SimCameraDeviceEnumerator::new(),
            catalog,
            camera_runtime: SimCameraRuntime::new(seed),
            camera_decoder: SimCameraDecoder::new(),
            reconciler: CameraReconciler::new(),
            camera: CameraSessionCore::new(),
            camera_open: false,
            camera_opens: 0,
            camera_reconnects: 0,
            camera_retries: 0,
            camera_topology_closes: 0,
            camera_ambiguities: 0,
            camera_ambiguity_resolutions: 0,
            camera_ambiguity_rejections: 0,
            camera_stale_probes_rejected: 0,
            camera_retry_deadline_noops: 0,
            camera_retry_backoff_ns: 0,
            retry_attempt: 0,
            pending_retry_fault: None,
            config: CameraConfigurationRuntime::new(),
            config_readbacks: 0,
            session_reopens: 0,
            core: None,
            preview: None,
            storage: None,
            storage_handle: None,
            epoch: None,
            epoch_sequence: 0,
            piezo_machine: PiezoMachine::new(),
            piezo_link: SimPiezoLink::new(),
            piezo_clock: SimReaderClock::new(),
            piezo_waiter: SimReaderWaiter::new(),
            piezo_connected: false,
            next_piezo_tick: 1000,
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
            faults_recovered: 0,
            hold_rerun_consumer: false,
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

    fn storage_ref(&self) -> Result<&VfsRecordingStorage, SimulationError> {
        match self.storage.as_ref() {
            Some(storage) => Ok(storage),
            None => Err(SimulationError::Invariant { code: 10 }),
        }
    }

    fn storage_mut(&mut self) -> Result<&mut VfsRecordingStorage, SimulationError> {
        match self.storage.as_mut() {
            Some(storage) => Ok(storage),
            None => Err(SimulationError::Invariant { code: 11 }),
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
        if recovered {
            self.faults_recovered = self.faults_recovered.saturating_add(1);
        }
        emit(context, AcquisitionTraceEvent::Fault { fault, recovered })
    }

    fn step_delay_ns(&mut self, ordinal: u32) -> u64 {
        match ordinal {
            1 => 300_000 + self.rng_camera.below(200_001),
            2 => 250_000 + self.rng_camera.below(100_001),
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
        let mut delay = self.step_delay_ns(ordinal);
        let now_ns = context.now().nanoseconds();
        if let CameraConnection::RetryWait { retry_at, .. } = self.reconciler.connection() {
            let deadline_ns = (*retry_at).nanoseconds();
            if deadline_ns >= now_ns {
                delay = deadline_ns.saturating_sub(now_ns).saturating_add(1);
            }
        }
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

    fn sync_reconciler_open(
        &mut self,
        context: &mut ScenarioContext<'_>,
        generation: ReconcileGeneration,
        identity: CameraIdentity,
        now_ns: u64,
    ) -> Result<(), SimulationError> {
        let now = MonoTime::from_nanoseconds(now_ns);
        let action = self.reconciler.complete_probe(
            generation,
            CameraProbeOutcome::OpenSucceeded { identity },
            now,
            PROVIDER,
        );
        self.emit_reconcile_action(context, &action, now_ns)?;
        if matches!(self.reconciler.connection(), CameraConnection::Open { .. }) {
            Ok(())
        } else {
            Err(SimulationError::Invariant { code: 63 })
        }
    }

    fn emit_reconcile_action(
        &mut self,
        context: &mut ScenarioContext<'_>,
        action: &CameraReconcileAction,
        now_ns: u64,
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
            CameraReconcileAction::Open {
                generation,
                identity,
            } => {
                let sequence = generation.sequence();
                let reopening = self.camera_opens > 0 && !self.camera_open;
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::Opening,
                        generation: sequence,
                        devices: 1,
                        attempt: 1,
                    },
                )?;
                self.open_camera_session();
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::Opened,
                        generation: sequence,
                        devices: 1,
                        attempt: 1,
                    },
                )?;
                self.sync_reconciler_open(context, *generation, identity.clone(), now_ns)?;
                if reopening {
                    self.camera_reconnects = self.camera_reconnects.saturating_add(1);
                    emit(
                        context,
                        AcquisitionTraceEvent::Camera {
                            action: AcquisitionCameraAction::Reopened,
                            generation: sequence,
                            devices: 1,
                            attempt: 1,
                        },
                    )?;
                }
            }
            CameraReconcileAction::CloseCurrent { .. } => {
                let generation = self
                    .reconciler
                    .pending_probe()
                    .map_or(0, |probe| probe.sequence());
                self.camera_topology_closes = self.camera_topology_closes.saturating_add(1);
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::HotplugDetached,
                        generation,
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
                        generation,
                        devices: 0,
                        attempt: 0,
                    },
                )?;
            }
            CameraReconcileAction::ResolveAmbiguity {
                generation,
                candidates,
            } => {
                self.camera_ambiguities = self.camera_ambiguities.saturating_add(1);
                let now = MonoTime::from_nanoseconds(now_ns);
                let unknown = enumerated_camera_with(CAMERA_UNKNOWN_SERIAL, 9).identity(PROVIDER);
                match self.reconciler.resolve_ambiguity(*generation, unknown, now) {
                    Err(CameraAmbiguityResolutionError::UnknownCandidate(_)) => {
                        self.camera_ambiguity_rejections =
                            self.camera_ambiguity_rejections.saturating_add(1);
                    }
                    _ => return Err(SimulationError::Invariant { code: 65 }),
                }
                let Some(candidate) = candidates.first().cloned() else {
                    return Err(SimulationError::Invariant { code: 66 });
                };
                let stale_generation =
                    ReconcileGeneration::from_sequence(generation.sequence().saturating_add(1));
                match self
                    .reconciler
                    .resolve_ambiguity(stale_generation, candidate.clone(), now)
                {
                    Err(CameraAmbiguityResolutionError::StaleGeneration { .. }) => {
                        self.camera_ambiguity_rejections =
                            self.camera_ambiguity_rejections.saturating_add(1);
                    }
                    _ => return Err(SimulationError::Invariant { code: 67 }),
                }
                match self
                    .reconciler
                    .resolve_ambiguity(*generation, candidate, now)
                {
                    Ok(resolved) => {
                        self.camera_ambiguity_resolutions =
                            self.camera_ambiguity_resolutions.saturating_add(1);
                        self.emit_reconcile_action(context, &resolved, now_ns)?;
                    }
                    Err(source) => {
                        return Err(SimulationError::InvariantSource {
                            code: 68,
                            source: SimulationCause::CameraAmbiguity(source),
                        });
                    }
                }
            }
            CameraReconcileAction::RetryScheduled {
                generation,
                attempt,
                retry_at,
                ..
            } => {
                self.camera_retries = self.camera_retries.saturating_add(1);
                self.retry_attempt = *attempt;
                self.camera_retry_backoff_ns = retry_at.nanoseconds().saturating_sub(now_ns);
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
            CameraReconcileAction::Noop => {}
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
        self.emit_reconcile_action(context, &action, now_ns)
    }

    fn discover_cameras(&self) -> CameraProbeOutcome {
        match self.catalog.discover(&self.enumerator) {
            Ok(discovered) => CameraProbeOutcome::Enumerated(
                discovered
                    .iter()
                    .map(|camera| camera.as_enumerated())
                    .collect(),
            ),
            Err(error) => CameraProbeOutcome::EnumerationFailed(error),
        }
    }

    fn complete_camera_probe(
        &mut self,
        context: &mut ScenarioContext<'_>,
        outcome: CameraProbeOutcome,
        now_ns: u64,
    ) -> Result<CameraReconcileAction, SimulationError> {
        let Some(generation) = self.reconciler.pending_probe() else {
            return Err(SimulationError::Invariant { code: 60 });
        };
        if let CameraProbeOutcome::Enumerated(devices) = &outcome {
            emit(
                context,
                AcquisitionTraceEvent::Camera {
                    action: AcquisitionCameraAction::Enumerated,
                    generation: generation.sequence(),
                    devices: devices.len() as u64,
                    attempt: 0,
                },
            )?;
        }
        let action = self.reconciler.complete_probe(
            generation,
            outcome,
            MonoTime::from_nanoseconds(now_ns),
            PROVIDER,
        );
        self.emit_reconcile_action(context, &action, now_ns)?;
        Ok(action)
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
        let (_serial, model) =
            self.camera
                .begin_reopen()
                .map_err(|source| SimulationError::InvariantSource {
                    code: 120,
                    source: SimulationCause::CameraReopen(source),
                })?;
        self.camera
            .reopen_succeeded(device_info(), model)
            .map_err(|source| SimulationError::InvariantSource {
                code: 121,
                source: SimulationCause::CameraReopen(source),
            })?;
        self.camera_open = true;
        Ok(())
    }

    fn poll_camera(&mut self, now_ns: u64) -> SimCameraPoll {
        let now = HostTime::from_nanoseconds(now_ns, EPOCH_UNIX_BASE_NS.saturating_add(now_ns));
        match self.camera_runtime.poll_event(now) {
            CameraRuntimeEvent::Block(block) => match self.camera_decoder.decode(&block) {
                Ok(Some(batch)) => SimCameraPoll::Batch(Arc::new(batch)),
                Ok(None) => SimCameraPoll::Idle,
                Err(failure) => SimCameraPoll::Failure(failure),
            },
            CameraRuntimeEvent::Idle => SimCameraPoll::Idle,
            CameraRuntimeEvent::Overflow => SimCameraPoll::Overflow,
            CameraRuntimeEvent::Disconnected(failure) => SimCameraPoll::Disconnected(failure),
            CameraRuntimeEvent::DriverFailure(message) => SimCameraPoll::Failure(
                AcquisitionFailure::new(AcquisitionFailureKind::Driver, message),
            ),
        }
    }

    fn next_camera_batch(&mut self, now_ns: u64) -> Result<Arc<CapturedBatch>, SimulationError> {
        match self.poll_camera(now_ns) {
            SimCameraPoll::Batch(batch) => Ok(batch),
            _ => Err(SimulationError::Invariant { code: 50 }),
        }
    }

    fn generate_camera_batch(
        &mut self,
        now_ns: u64,
        event_count: usize,
        hot_pixel_events: usize,
    ) -> Result<Arc<CapturedBatch>, SimulationError> {
        self.camera_runtime
            .enqueue_next_batch(event_count, hot_pixel_events);
        self.next_camera_batch(now_ns)
    }

    fn route_generated_batch(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        event_count: usize,
        hot_pixel_events: usize,
        membership: Option<RecordEpoch>,
    ) -> Result<(), SimulationError> {
        let batch = self.generate_camera_batch(now_ns, event_count, hot_pixel_events)?;
        self.route_batch(context, now_ns, batch, membership)?;
        self.pump_preview(context)
    }

    fn ensure_piezo_streaming(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
    ) -> Result<(), SimulationError> {
        if !self.piezo_connected {
            self.piezo_clock.advance_to(now_ns);
            let now = self.piezo_clock.now();
            if self.piezo_machine.connect(PIEZO_PORT, now).is_err() {
                return Err(SimulationError::Invariant { code: 70 });
            }
            self.piezo_connected = true;
        }
        let mut attempts = 0_u32;
        while !matches!(self.piezo_machine.phase(), PiezoPhase::Streaming { .. }) {
            if attempts >= 4 {
                return Err(SimulationError::Invariant { code: 71 });
            }
            let host_mono_ns = context.now().nanoseconds();
            let step = {
                let Self {
                    piezo_machine,
                    piezo_link,
                    piezo_clock,
                    ..
                } = self;
                piezo_machine.poll(piezo_link, piezo_clock, host_mono_ns)
            };
            if let Some(wait) = step.wait
                && !wait.is_zero()
            {
                self.piezo_waiter.wait(wait);
            }
            match step.output {
                PiezoStepOutput::None => {
                    attempts = attempts.saturating_add(1);
                }
                PiezoStepOutput::Failed(error) => {
                    self.note_piezo_input_failure(context, error.message)?;
                    return Err(SimulationError::Invariant { code: 72 });
                }
                PiezoStepOutput::Batch(_) | PiezoStepOutput::Done(_) => {
                    return Err(SimulationError::Invariant { code: 73 });
                }
            }
        }
        Ok(())
    }

    fn produce_piezo_batch(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        sample_count: usize,
    ) -> Result<Arc<PiezoBatch>, SimulationError> {
        self.ensure_piezo_streaming(context, now_ns)?;
        let host_mono_ns = context.now().nanoseconds();
        let mut chunk = String::new();
        for _ in 0..sample_count {
            let raw = self.rng_piezo.below(4096) as u16;
            let ticks = self.next_piezo_tick;
            self.next_piezo_tick = self.next_piezo_tick.saturating_add(50);
            push_output_line(&mut chunk, format_args!("{ticks},{raw}"));
        }
        self.piezo_link.queue_sample_lines(chunk.into_bytes());
        let mut attempts = 0_u32;
        loop {
            if attempts >= 6 {
                return Err(SimulationError::Invariant { code: 74 });
            }
            let step = {
                let Self {
                    piezo_machine,
                    piezo_link,
                    piezo_clock,
                    ..
                } = self;
                piezo_machine.poll(piezo_link, piezo_clock, host_mono_ns)
            };
            if let Some(wait) = step.wait
                && !wait.is_zero()
            {
                self.piezo_waiter.wait(wait);
            }
            match step.output {
                PiezoStepOutput::Batch(batch) => return Ok(Arc::new(batch)),
                PiezoStepOutput::None => {
                    attempts = attempts.saturating_add(1);
                    self.piezo_waiter.wait(BATCH_MAX_AGE);
                    self.piezo_clock.advance_by(BATCH_MAX_AGE);
                }
                PiezoStepOutput::Failed(error) => {
                    self.note_piezo_input_failure(context, error.message)?;
                    return Err(SimulationError::Invariant { code: 75 });
                }
                PiezoStepOutput::Done(_) => {
                    return Err(SimulationError::Invariant { code: 76 });
                }
            }
        }
    }

    fn route_generated_piezo(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        membership: Option<RecordEpoch>,
        sample_count: usize,
    ) -> Result<(), SimulationError> {
        let batch = self.produce_piezo_batch(context, now_ns, sample_count)?;
        self.route_piezo_batch(context, now_ns, membership, batch)
    }

    fn note_piezo_input_failure(
        &mut self,
        context: &mut ScenarioContext<'_>,
        message: String,
    ) -> Result<(), SimulationError> {
        if let Some(core) = self.core.as_mut() {
            core.note_piezo_failure(message);
        }
        emit(
            context,
            AcquisitionTraceEvent::Channel {
                channel: AcquisitionChannel::PiezoInput,
                health: AcquisitionChannelHealth::Failed,
            },
        )
    }

    fn stop_piezo(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        if !self.piezo_connected {
            return Ok(());
        }
        self.piezo_machine.request_stop();
        let host_mono_ns = context.now().nanoseconds();
        let step = {
            let Self {
                piezo_machine,
                piezo_link,
                piezo_clock,
                ..
            } = self;
            piezo_machine.poll(piezo_link, piezo_clock, host_mono_ns)
        };
        if let Some(wait) = step.wait
            && !wait.is_zero()
        {
            self.piezo_waiter.wait(wait);
        }
        match step.output {
            PiezoStepOutput::Done(_) | PiezoStepOutput::None | PiezoStepOutput::Batch(_) => {}
            PiezoStepOutput::Failed(error) => {
                self.note_piezo_input_failure(context, error.message)?;
                return Err(SimulationError::Invariant { code: 77 });
            }
        }
        self.piezo_connected = false;
        Ok(())
    }

    fn emit_queue_bounds(&self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let Some(core) = self.core.as_ref() else {
            return Ok(());
        };
        core.queue()
            .verify_invariants()
            .map_err(|source| SimulationError::InvariantSource {
                code: 21,
                source: SimulationCause::Queue(source),
            })?;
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
        if !self.hold_rerun_consumer
            && let Some(core) = self.core.as_mut()
        {
            let _ = core.rerun_mut().take_batch();
            let _ = core.rerun_mut().take_piezo();
        }
        Ok(())
    }

    fn route_piezo_batch(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        membership: Option<RecordEpoch>,
        batch: Arc<PiezoBatch>,
    ) -> Result<(), SimulationError> {
        let sample_count = batch.samples.len() as u64;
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
                samples: sample_count,
                outcome: trace_outcome,
            },
        )?;
        self.emit_queue_bounds(context)?;
        self.emit_rerun_snapshot(context, None)?;
        if !self.hold_rerun_consumer
            && let Some(core) = self.core.as_mut()
        {
            let _ = core.rerun_mut().take_batch();
            let _ = core.rerun_mut().take_piezo();
        }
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
                        let block_bytes = encode_raw_block_payload(&batch);
                        let receipt = RawBlockReceipt {
                            unix_ns: log_time_ns,
                            monotonic_ns: now_ns,
                        };
                        let admit = {
                            let storage = self.storage_mut()?;
                            storage.admit_raw_block(handle, receipt, &block_bytes)
                        };
                        match admit {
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
                        let submit = {
                            let storage = self.storage_mut()?;
                            storage.submit_mcap_batch(handle, &batch, log_time_ns)
                        };
                        if let Err(error) = submit {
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
                        let submit = {
                            let storage = self.storage_mut()?;
                            storage.submit_mcap_piezo(handle, &batch, log_time_ns)
                        };
                        if let Err(error) = submit {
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
                    } else {
                        self.derived_failed = true;
                    }
                    let Some(core) = self.core.as_mut() else {
                        return Err(SimulationError::Invariant { code: 20 });
                    };
                    core.queue_mut().complete_batch_operation(payload_bytes);
                }
                RecordingQueueEntry::RawPiezo { batch, .. } => {
                    let spool = {
                        let storage = self.storage_mut()?;
                        storage.append_piezo_spool(handle, &batch)
                    };
                    if let Err(error) = spool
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
                        let submit = {
                            let storage = self.storage_mut()?;
                            storage.submit_mcap_piezo(handle, &batch, log_time_ns)
                        };
                        if let Err(error) = submit {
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
                let message = failure.message().to_owned();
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
                preview.recover(settings, now).map_err(|source| {
                    SimulationError::InvariantSource {
                        code: 31,
                        source: SimulationCause::Preview(source),
                    }
                })?;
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
            preview.update_settings(settings, now).map_err(|source| {
                SimulationError::InvariantSource {
                    code: 33,
                    source: SimulationCause::Preview(source),
                }
            })?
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
        self.emit_reconcile_action(context, &startup, now_ns)?;
        match fault {
            Some(AcquisitionFault::EnumerationFailed) => {
                self.enumerator
                    .fail_next_enumeration(CameraDiscoveryError::Usb(
                        "simulated USB enumeration failure".to_owned(),
                    ));
                let outcome = self.discover_cameras();
                let _ = self.complete_camera_probe(context, outcome, now_ns)?;
                self.enumerator.clear_enumeration_failure();
                self.trigger_reconcile(context, CameraReconcileTrigger::HotplugAttach, now_ns)?;
                let outcome = self.discover_cameras();
                let _ = self.complete_camera_probe(context, outcome, now_ns)?;
                self.observe_fault(context, AcquisitionFault::EnumerationFailed, true)?;
            }
            Some(AcquisitionFault::UsbBusy) => {
                let discovered = self.catalog.discover(&self.enumerator).map_err(|source| {
                    SimulationError::InvariantSource {
                        code: 81,
                        source: SimulationCause::CameraDiscovery(source),
                    }
                })?;
                let Some(camera) = discovered.first() else {
                    return Err(SimulationError::Invariant { code: 82 });
                };
                let generation = match self.reconciler.pending_probe() {
                    Some(generation) => generation.sequence(),
                    None => return Err(SimulationError::Invariant { code: 83 }),
                };
                emit(
                    context,
                    AcquisitionTraceEvent::Camera {
                        action: AcquisitionCameraAction::Enumerated,
                        generation,
                        devices: discovered.len() as u64,
                        attempt: 0,
                    },
                )?;
                let outcome = CameraProbeOutcome::OpenFailed {
                    identity: camera.identity(),
                    failure: CameraOpenFailure::new(
                        CameraOpenErrorKind::Busy,
                        "simulated camera busy",
                    ),
                };
                let action = self.complete_camera_probe(context, outcome, now_ns)?;
                if !matches!(&action, CameraReconcileAction::RetryScheduled { .. }) {
                    return Err(SimulationError::Invariant { code: 84 });
                }
                let early_deadline = self
                    .reconciler
                    .trigger(CameraReconcileTrigger::RetryDeadline, now);
                match early_deadline {
                    CameraReconcileAction::Noop => {
                        self.camera_retry_deadline_noops =
                            self.camera_retry_deadline_noops.saturating_add(1);
                        self.pending_retry_fault = Some(AcquisitionFault::UsbBusy);
                    }
                    _ => return Err(SimulationError::Invariant { code: 85 }),
                }
            }
            Some(AcquisitionFault::HotplugDisconnect) => {
                let outcome = self.discover_cameras();
                let _ = self.complete_camera_probe(context, outcome, now_ns)?;
                self.camera_runtime.enqueue_disconnected();
                match self.poll_camera(now_ns) {
                    SimCameraPoll::Disconnected(failure) => {
                        let _ = failure.category();
                    }
                    _ => return Err(SimulationError::Invariant { code: 86 }),
                }
                self.enumerator.set_attached(false);
                let detach_action = self
                    .reconciler
                    .trigger(CameraReconcileTrigger::HotplugDetach, now);
                self.emit_reconcile_action(context, &detach_action, now_ns)?;
                if !matches!(&detach_action, CameraReconcileAction::CloseCurrent { .. }) {
                    return Err(SimulationError::Invariant { code: 87 });
                }
                let Some(detached_generation) = self.reconciler.pending_probe() else {
                    return Err(SimulationError::Invariant { code: 88 });
                };
                let stale_generation = ReconcileGeneration::from_sequence(
                    detached_generation.sequence().saturating_sub(1),
                );
                let stale_outcome = CameraProbeOutcome::Enumerated(vec![enumerated_camera()]);
                let stale_action =
                    self.reconciler
                        .complete_probe(stale_generation, stale_outcome, now, PROVIDER);
                match stale_action {
                    CameraReconcileAction::Noop => {
                        self.camera_stale_probes_rejected =
                            self.camera_stale_probes_rejected.saturating_add(1);
                    }
                    _ => return Err(SimulationError::Invariant { code: 89 }),
                }
                let outcome = self.discover_cameras();
                let _ = self.complete_camera_probe(context, outcome, now_ns)?;
                self.enumerator.set_attached(true);
                self.enumerator.set_ambiguity_candidates(true);
                let attach_action = self
                    .reconciler
                    .trigger(CameraReconcileTrigger::HotplugAttach, now);
                self.emit_reconcile_action(context, &attach_action, now_ns)?;
                if !matches!(&attach_action, CameraReconcileAction::Enumerate { .. }) {
                    return Err(SimulationError::Invariant { code: 90 });
                }
                let outcome = self.discover_cameras();
                let action = self.complete_camera_probe(context, outcome, now_ns)?;
                if !matches!(&action, CameraReconcileAction::ResolveAmbiguity { .. }) {
                    return Err(SimulationError::Invariant { code: 91 });
                }
                self.enumerator.set_ambiguity_candidates(false);
                if !self.camera_open
                    || !matches!(self.reconciler.connection(), CameraConnection::Open { .. })
                {
                    return Err(SimulationError::Invariant { code: 92 });
                }
                self.observe_fault(context, AcquisitionFault::HotplugDisconnect, true)?;
            }
            _ => {
                let outcome = self.discover_cameras();
                let _ = self.complete_camera_probe(context, outcome, now_ns)?;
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
        if matches!(
            self.reconciler.connection(),
            CameraConnection::RetryWait { .. }
        ) {
            let deadline_action = self.reconciler.trigger(
                CameraReconcileTrigger::RetryDeadline,
                MonoTime::from_nanoseconds(now_ns),
            );
            if !matches!(&deadline_action, CameraReconcileAction::Enumerate { .. }) {
                return Err(SimulationError::Invariant { code: 93 });
            }
            self.emit_reconcile_action(context, &deadline_action, now_ns)?;
            let outcome = self.discover_cameras();
            let action = self.complete_camera_probe(context, outcome, now_ns)?;
            let recovery_generation = match &action {
                CameraReconcileAction::Open { generation, .. } => *generation,
                _ => return Err(SimulationError::Invariant { code: 94 }),
            };
            emit(
                context,
                AcquisitionTraceEvent::Camera {
                    action: AcquisitionCameraAction::RetryRecovered,
                    generation: recovery_generation.sequence(),
                    devices: 1,
                    attempt: self.retry_attempt,
                },
            )?;
            if let Some(retry_fault) = self.pending_retry_fault.take() {
                self.observe_fault(context, retry_fault, true)?;
            }
        }
        if !self.camera_open {
            return Err(SimulationError::Invariant { code: 95 });
        }
        let initial = initial_state_from_sensor(
            &DeviceSensorConfiguration::default(),
            SESSION_GENERATION,
            ACCUMULATION_MS,
            TARGET_FPS,
        )
        .map_err(|source| SimulationError::InvariantSource {
            code: 101,
            source: SimulationCause::Configuration(source),
        })?;
        let idle_phase = initial.recording.phase;
        self.config.replace(initial);
        let mut next_request_id = 2_u64;
        if fault == Some(AcquisitionFault::BadConfiguration) {
            let mut invalid = self
                .config
                .state()
                .cloned()
                .ok_or(SimulationError::Invariant { code: 102 })?;
            invalid.request_id = next_request_id;
            next_request_id = next_request_id.saturating_add(1);
            invalid.visualization.target_fps = 0;
            let invalid_decision =
                self.config
                    .apply_request(invalid.clone(), false, false, idle_phase, false);
            if !matches!(
                invalid_decision,
                CameraConfigurationDecision::Rejected {
                    category: FailureCategory::CameraConfiguration,
                    ..
                }
            ) {
                return Err(SimulationError::Invariant { code: 103 });
            }
            emit(
                context,
                AcquisitionTraceEvent::Configuration {
                    decision: AcquisitionConfigurationDecision::RejectedInvalid,
                    request_id: invalid.request_id,
                    session_generation: SESSION_GENERATION,
                },
            )?;
            self.camera_runtime.fail_next_configuration = true;
            match self.camera_runtime.update_configuration(&invalid.requested) {
                Err(failure) => {
                    let _ = failure.category();
                }
                Ok(()) => return Err(SimulationError::Invariant { code: 104 }),
            }
        }
        if fault == Some(AcquisitionFault::ConfigurationStaleTicket) {
            let mut stale_generation = self
                .config
                .state()
                .cloned()
                .ok_or(SimulationError::Invariant { code: 105 })?;
            stale_generation.request_id = next_request_id;
            next_request_id = next_request_id.saturating_add(1);
            stale_generation.session_generation = SESSION_GENERATION.saturating_sub(1);
            stale_generation.requested.enable_external_trigger =
                !stale_generation.requested.enable_external_trigger;
            let stale_decision = self.config.apply_request(
                stale_generation.clone(),
                false,
                false,
                idle_phase,
                false,
            );
            if !matches!(stale_decision, CameraConfigurationDecision::StaleGeneration) {
                return Err(SimulationError::Invariant { code: 106 });
            }
            emit(
                context,
                AcquisitionTraceEvent::Configuration {
                    decision: AcquisitionConfigurationDecision::RejectedStaleGeneration,
                    request_id: stale_generation.request_id,
                    session_generation: stale_generation.session_generation,
                },
            )?;
        }
        let mut request = self
            .config
            .state()
            .cloned()
            .ok_or(SimulationError::Invariant { code: 107 })?;
        request.request_id = next_request_id;
        request.session_generation = SESSION_GENERATION;
        request.requested.enable_external_trigger = !request.requested.enable_external_trigger;
        let apply_decision =
            self.config
                .apply_request(request.clone(), false, false, idle_phase, false);
        if !matches!(
            apply_decision,
            CameraConfigurationDecision::BeginSensorApply
        ) {
            return Err(SimulationError::Invariant { code: 108 });
        }
        self.camera_runtime
            .update_configuration(&request.requested)
            .map_err(|source| SimulationError::InvariantSource {
                code: 109,
                source: SimulationCause::Acquisition(source),
            })?;
        emit(
            context,
            AcquisitionTraceEvent::Configuration {
                decision: AcquisitionConfigurationDecision::BeginSensorApply,
                request_id: request.request_id,
                session_generation: SESSION_GENERATION,
            },
        )?;
        let ticket = CameraConfigurationTicket::new(SESSION_GENERATION, request.request_id);
        if !self.config.begin_sensor_call(ticket) {
            return Err(SimulationError::Invariant { code: 110 });
        }
        if fault == Some(AcquisitionFault::ConfigurationStaleTicket) {
            let stale_ticket = CameraConfigurationTicket::new(
                SESSION_GENERATION,
                request.request_id.saturating_sub(1),
            );
            let stale_decision = self
                .config
                .reconcile_submission(Ok(Some(CameraConfigurationSubmission {
                    ticket: stale_ticket,
                    status: CameraConfigurationCallStatus::DriverCallReturned,
                })))
                .map_err(|source| SimulationError::InvariantSource {
                    code: 111,
                    source: SimulationCause::CameraConfigurationSubmission(source),
                })?;
            if !matches!(
                stale_decision,
                Some(CameraConfigurationDecision::Rejected {
                    category: FailureCategory::ConfigurationStaleCompletion,
                    ..
                })
            ) {
                return Err(SimulationError::Invariant { code: 112 });
            }
            emit(
                context,
                AcquisitionTraceEvent::Configuration {
                    decision: AcquisitionConfigurationDecision::RejectedStaleTicket,
                    request_id: stale_ticket.request_id,
                    session_generation: ticket.session_generation,
                },
            )?;
            let lost = self
                .config
                .reconcile_submission(Ok(Some(CameraConfigurationSubmission {
                    ticket,
                    status: CameraConfigurationCallStatus::NotificationLost,
                })))
                .map_err(|source| SimulationError::InvariantSource {
                    code: 113,
                    source: SimulationCause::CameraConfigurationSubmission(source),
                })?;
            if lost.is_none() || !self.config.is_quarantined() {
                return Err(SimulationError::Invariant { code: 114 });
            }
            emit(
                context,
                AcquisitionTraceEvent::Configuration {
                    decision: AcquisitionConfigurationDecision::Quarantined,
                    request_id: request.request_id,
                    session_generation: SESSION_GENERATION,
                },
            )?;
            self.reopen_camera_session()?;
            self.session_reopens = self.session_reopens.saturating_add(1);
            let previous = self
                .config
                .state()
                .cloned()
                .ok_or(SimulationError::Invariant { code: 115 })?;
            let reopened =
                reopened_state_from_sensor(&previous.requested, &previous, REOPENED_GENERATION)
                    .map_err(|source| SimulationError::InvariantSource {
                        code: 116,
                        source: SimulationCause::Configuration(source),
                    })?;
            self.camera_runtime
                .update_configuration(&reopened.requested)
                .map_err(|source| SimulationError::InvariantSource {
                    code: 117,
                    source: SimulationCause::Acquisition(source),
                })?;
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
                .map_err(|source| SimulationError::InvariantSource {
                    code: 118,
                    source: SimulationCause::CameraConfigurationSubmission(source),
                })?;
            if good.is_none() {
                return Err(SimulationError::Invariant { code: 119 });
            }
            emit(
                context,
                AcquisitionTraceEvent::Configuration {
                    decision: AcquisitionConfigurationDecision::DriverCallReturned,
                    request_id: request.request_id,
                    session_generation: SESSION_GENERATION,
                },
            )?;
            self.reopen_camera_session()?;
            self.session_reopens = self.session_reopens.saturating_add(1);
            let previous = self
                .config
                .state()
                .cloned()
                .ok_or(SimulationError::Invariant { code: 120 })?;
            let reopened =
                reopened_state_from_sensor(&previous.requested, &previous, REOPENED_GENERATION)
                    .map_err(|source| SimulationError::InvariantSource {
                        code: 121,
                        source: SimulationCause::Configuration(source),
                    })?;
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
            if fault == Some(AcquisitionFault::BadConfiguration) {
                self.observe_fault(context, AcquisitionFault::BadConfiguration, true)?;
            }
        }
        if self.config.recording_requires_reopen() {
            return Err(SimulationError::Invariant { code: 122 });
        }
        Ok(())
    }

    fn step_hot_pixel_and_decode(
        &mut self,
        context: &mut ScenarioContext<'_>,
        now_ns: u64,
        fault: Option<AcquisitionFault>,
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
        self.camera_runtime.enqueue_hot_pixel_baseline();
        let baseline_batch = self.next_camera_batch(now_ns)?;
        self.route_batch(context, now_ns, baseline_batch, None)?;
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
        let packet = hot_pixel_report_packet(&report).map_err(|source| {
            SimulationError::InvariantSource {
                code: 132,
                source: SimulationCause::Protocol(source),
            }
        })?;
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
        if fault == Some(AcquisitionFault::ProtocolOverflow) {
            self.camera_runtime.enqueue_overflow();
            match self.poll_camera(now_ns) {
                SimCameraPoll::Overflow => {
                    self.protocol_overflows = self.protocol_overflows.saturating_add(1);
                }
                _ => return Err(SimulationError::Invariant { code: 137 }),
            }
            self.camera_runtime.enqueue_regressed_batch(4, 4_000);
            let regressed = self.next_camera_batch(now_ns)?;
            self.route_batch(context, now_ns, regressed, None)?;
            self.route_generated_batch(context, now_ns, 6, 0, None)?;
            self.observe_fault(context, AcquisitionFault::ProtocolOverflow, true)?;
        } else if fault == Some(AcquisitionFault::DecodeError) {
            self.camera_decoder.fail_next_decode = true;
            self.camera_runtime.enqueue_next_batch(6, 0);
            match self.poll_camera(now_ns) {
                SimCameraPoll::Failure(failure) => {
                    let _ = failure.category();
                    self.decode_errors = self.decode_errors.saturating_add(1);
                }
                _ => return Err(SimulationError::Invariant { code: 138 }),
            }
            self.route_generated_batch(context, now_ns, 6, 0, None)?;
            self.observe_fault(context, AcquisitionFault::DecodeError, true)?;
        }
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
            RECORDING_PATH,
            false,
            self.config.state(),
            None,
            self.config.recording_requires_reopen(),
        )
        .map_err(|source| SimulationError::InvariantSource {
            code: 141,
            source: SimulationCause::RecordingConfiguration(source),
        })?;
        let request = RecordingStorageRequest {
            recording_path: RECORDING_PATH.to_owned(),
            raw_path: RAW_PATH.to_owned(),
            info: device_info(),
            model: CameraModelId::new("prophesee_evk4"),
            configuration: configuration.clone(),
        };
        let handle = if fault == Some(AcquisitionFault::StorageStartFailure) {
            {
                let storage = self.storage_mut()?;
                storage.inject_vfs_fault(
                    VfsOperation::CreateFile,
                    Some(RAW_PATH),
                    1,
                    FaultOutcome::IoError {
                        class: IoErrorClass::PermissionDenied,
                    },
                )?;
                if storage.create_recording(&request).is_ok() {
                    return Err(SimulationError::Invariant { code: 142 });
                }
            }
            self.start_rejections = self.start_rejections.saturating_add(1);
            let handle = {
                let storage = self.storage_mut()?;
                storage.create_recording(&request).map_err(|source| {
                    SimulationError::InvariantSource {
                        code: 143,
                        source: SimulationCause::RecordingStorage(source),
                    }
                })?
            };
            {
                let storage = self.storage_mut()?;
                storage.clear_vfs_faults();
            }
            self.observe_fault(context, AcquisitionFault::StorageStartFailure, true)?;
            handle
        } else {
            let storage = self.storage_mut()?;
            storage.create_recording(&request).map_err(|source| {
                SimulationError::InvariantSource {
                    code: 144,
                    source: SimulationCause::RecordingStorage(source),
                }
            })?
        };
        self.storage_handle = Some(handle);
        let open_spool = {
            let storage = self.storage_mut()?;
            storage.open_piezo_spool(handle)
        };
        if let Err(error) = open_spool {
            self.piezo_spool_failed = true;
            if let Some(core) = self.core.as_mut() {
                core.channels_mut().latch_failure(
                    ChannelId::PiezoSpool,
                    FailureCategory::PiezoSpool,
                    error.to_string(),
                );
            }
            emit(
                context,
                AcquisitionTraceEvent::Channel {
                    channel: AcquisitionChannel::PiezoSpool,
                    health: AcquisitionChannelHealth::Failed,
                },
            )?;
        }
        let epoch = {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            core.begin_raw_recording(RECORDING_PATH, RAW_PATH)
                .map_err(|source| SimulationError::InvariantSource {
                    code: 145,
                    source: SimulationCause::RecordingStart(source),
                })?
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
        let start_entry = RecordingQueueEntry::start(RECORDING_PATH, &configuration, handle);
        {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            core.queue_mut()
                .push_control(start_entry)
                .map_err(|source| SimulationError::InvariantSource {
                    code: 146,
                    source: SimulationCause::Queue(source),
                })?;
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
            let overflow_batch = self.generate_camera_batch(now_ns, 8, 0)?;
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
                .map_err(|source| SimulationError::InvariantSource {
                    code: 148,
                    source: SimulationCause::Queue(source),
                })?;
            if small.push_batch(overflow_batch).is_ok() {
                return Err(SimulationError::Invariant { code: 149 });
            }
            small
                .verify_invariants()
                .map_err(|source| SimulationError::InvariantSource {
                    code: 150,
                    source: SimulationCause::Queue(source),
                })?;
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
            let event_count = 6 + self.rng_data.below(5) as usize;
            self.route_generated_batch(context, now_ns, event_count, 0, Some(epoch))?;
        }
        self.drain_recording(context, now_ns)?;
        self.route_generated_piezo(context, now_ns, Some(epoch), 4)?;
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
        let preview_skipped_before = self
            .preview
            .as_ref()
            .map_or(0, |preview| preview.stats().skipped_batches);
        let rerun_skipped_before = self
            .core
            .as_ref()
            .map_or(0, |core| core.rerun().skipped_batches());
        let slow_preview = fault == Some(AcquisitionFault::SlowPreviewConsumer);
        let slow_rerun = fault == Some(AcquisitionFault::SlowRerunConsumer);
        self.hold_rerun_consumer = slow_rerun;
        if slow_preview || slow_rerun {
            for _ in 0..2 {
                let event_count = 8 + self.rng_data.below(4) as usize;
                let batch = self.generate_camera_batch(now_ns, event_count, 0)?;
                self.route_batch(context, now_ns, batch, Some(epoch))?;
                if !slow_preview {
                    self.pump_preview(context)?;
                }
            }
            self.drain_recording(context, now_ns)?;
            if slow_rerun {
                self.hold_rerun_consumer = false;
            }
            let preview_skipped_after = self
                .preview
                .as_ref()
                .map_or(0, |preview| preview.stats().skipped_batches);
            if slow_preview {
                if preview_skipped_after <= preview_skipped_before {
                    return Err(SimulationError::Invariant { code: 165 });
                }
                self.observe_fault(context, AcquisitionFault::SlowPreviewConsumer, true)?;
                self.pump_preview(context)?;
                self.drain_recording(context, now_ns)?;
            }
            let rerun_skipped_after = self
                .core
                .as_ref()
                .map_or(0, |core| core.rerun().skipped_batches());
            if slow_rerun {
                if rerun_skipped_after <= rerun_skipped_before {
                    return Err(SimulationError::Invariant { code: 166 });
                }
                self.observe_fault(context, AcquisitionFault::SlowRerunConsumer, true)?;
                if let Some(core) = self.core.as_mut() {
                    let _ = core.rerun_mut().take_batch();
                    let _ = core.rerun_mut().take_piezo();
                }
                let event_count = 8 + self.rng_data.below(4) as usize;
                self.route_generated_batch(context, now_ns, event_count, 0, Some(epoch))?;
                self.drain_recording(context, now_ns)?;
            }
        } else if fault == Some(AcquisitionFault::FailedPreviewConsumer) {
            let event_count = 8 + self.rng_data.below(4) as usize;
            let batch = self.generate_camera_batch(now_ns, event_count, 0)?;
            self.route_batch(context, now_ns, batch, Some(epoch))?;
            self.drain_recording(context, now_ns)?;
            let recoveries_before = self.preview_failures_recovered;
            if let Some(preview) = self.preview.as_mut() {
                preview.renderer_mut().fail_next_update = true;
            }
            self.pump_preview(context)?;
            if self.preview_failures_recovered == recoveries_before {
                return Err(SimulationError::Invariant { code: 161 });
            }
            self.observe_fault(context, AcquisitionFault::FailedPreviewConsumer, true)?;
            let event_count = 8 + self.rng_data.below(4) as usize;
            let batch = self.generate_camera_batch(now_ns, event_count, 0)?;
            self.route_batch(context, now_ns, batch, Some(epoch))?;
            self.drain_recording(context, now_ns)?;
            self.pump_preview(context)?;
        } else {
            for _ in 0..2 {
                let event_count = 8 + self.rng_data.below(4) as usize;
                self.route_generated_batch(context, now_ns, event_count, 0, Some(epoch))?;
                self.drain_recording(context, now_ns)?;
            }
        }
        self.hold_rerun_consumer = false;
        self.drain_recording(context, now_ns)?;
        self.route_generated_piezo(context, now_ns, Some(epoch), 2)?;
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
            {
                let storage = self.storage_mut()?;
                storage.inject_vfs_fault(
                    VfsOperation::Write,
                    Some(RECORDING_PATH),
                    1,
                    FaultOutcome::IoError {
                        class: IoErrorClass::Uncategorized,
                    },
                )?;
            }
            let before = self.derived_failed;
            let event_count = 8 + self.rng_data.below(4) as usize;
            self.route_generated_batch(context, now_ns, event_count, 0, Some(epoch))?;
            self.drain_recording(context, now_ns)?;
            {
                let storage = self.storage_mut()?;
                storage.clear_vfs_faults();
            }
            if before || !self.derived_failed {
                return Err(SimulationError::Invariant { code: 171 });
            }
            self.observe_fault(context, AcquisitionFault::StorageDerivedFailure, true)?;
            let event_count = 8 + self.rng_data.below(4) as usize;
            self.route_generated_batch(context, now_ns, event_count, 0, Some(epoch))?;
            self.drain_recording(context, now_ns)?;
        } else {
            for _ in 0..2 {
                let event_count = 8 + self.rng_data.below(4) as usize;
                self.route_generated_batch(context, now_ns, event_count, 0, Some(epoch))?;
            }
            self.drain_recording(context, now_ns)?;
            self.pump_preview(context)?;
        }
        if fault == Some(AcquisitionFault::StoragePiezoFailure) {
            {
                let storage = self.storage_mut()?;
                storage.inject_vfs_fault(
                    VfsOperation::Write,
                    Some(PIEZO_SPOOL_PATH),
                    1,
                    FaultOutcome::IoError {
                        class: IoErrorClass::Uncategorized,
                    },
                )?;
            }
            let before = self.piezo_spool_failed;
            self.route_generated_piezo(context, now_ns, Some(epoch), 3)?;
            self.drain_recording(context, now_ns)?;
            {
                let storage = self.storage_mut()?;
                storage.clear_vfs_faults();
            }
            if before || !self.piezo_spool_failed {
                return Err(SimulationError::Invariant { code: 172 });
            }
            self.observe_fault(context, AcquisitionFault::StoragePiezoFailure, true)?;
        } else {
            self.route_generated_piezo(context, now_ns, Some(epoch), 3)?;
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
        let event_count = 8 + self.rng_data.below(4) as usize;
        self.route_generated_batch(context, now_ns, event_count, 0, Some(epoch))?;
        self.drain_recording(context, now_ns)?;
        self.update_preview_settings(context, false)?;
        let event_count = 8 + self.rng_data.below(4) as usize;
        self.route_generated_batch(context, now_ns, event_count, 0, Some(epoch))?;
        self.drain_recording(context, now_ns)?;
        self.pump_preview(context)?;
        if let Some(core) = self.core.as_mut() {
            let _ = core.rerun_mut().take_batch();
            let _ = core.rerun_mut().take_piezo();
        }
        self.emit_rerun_snapshot(context, None)?;
        Ok(())
    }

    fn recover_derived_from_raw(
        &mut self,
        context: &mut ScenarioContext<'_>,
        epoch: RecordEpoch,
        handle: RecordingStorageHandle,
        completed_unix_ns: u64,
    ) -> Result<(), SimulationError> {
        {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            core.stats_mut().derived.begin_derivation();
        }
        let result = {
            let storage = self.storage_mut()?;
            storage.derive_mcap_from_raw(handle, completed_unix_ns)
        };
        match result {
            Ok(receipt) => {
                {
                    let Some(core) = self.core.as_mut() else {
                        return Err(SimulationError::Invariant { code: 20 });
                    };
                    core.complete_derived_recording(
                        epoch,
                        receipt.events_written,
                        receipt.triggers_written,
                        receipt.piezo_samples_written,
                        receipt.bytes_written,
                        None,
                    );
                    core.channels_mut()
                        .reset_for_new_recording(ChannelId::DerivedMcap);
                }
                self.derived_failed = false;
                emit(
                    context,
                    AcquisitionTraceEvent::Channel {
                        channel: AcquisitionChannel::DerivedMcap,
                        health: AcquisitionChannelHealth::Healthy,
                    },
                )?;
            }
            Err(error) => {
                let message = error.to_string();
                let already_failed = {
                    let Some(core) = self.core.as_ref() else {
                        return Err(SimulationError::Invariant { code: 20 });
                    };
                    core.channels().is_failed(ChannelId::DerivedMcap)
                };
                {
                    let Some(core) = self.core.as_mut() else {
                        return Err(SimulationError::Invariant { code: 20 });
                    };
                    if !already_failed {
                        core.channels_mut().latch_failure(
                            ChannelId::DerivedMcap,
                            FailureCategory::RecordingDerivedOutput,
                            message.clone(),
                        );
                    }
                    core.stats_mut()
                        .derived
                        .derivation_failed(DerivedOutputFailure::recovery(message));
                }
                if !already_failed {
                    emit(
                        context,
                        AcquisitionTraceEvent::Channel {
                            channel: AcquisitionChannel::DerivedMcap,
                            health: AcquisitionChannelHealth::Failed,
                        },
                    )?;
                }
                self.derived_failed = true;
            }
        }
        Ok(())
    }

    fn note_storage_cleanup_failure(
        &mut self,
        context: &mut ScenarioContext<'_>,
        channel: ChannelId,
        category: FailureCategory,
        error: &RecordingStorageError,
    ) -> Result<(), SimulationError> {
        let publish = {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            core.note_storage_cleanup_failure(channel, category, error)
                .publish
        };
        if publish {
            emit(
                context,
                AcquisitionTraceEvent::Channel {
                    channel: channel_trace(channel),
                    health: AcquisitionChannelHealth::Failed,
                },
            )?;
        }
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
        let spool_finish = if self.piezo_spool_failed {
            let result = {
                let storage = self.storage_mut()?;
                storage.preserve_piezo_spool(handle)
            };
            if let Err(error) = result {
                self.note_storage_cleanup_failure(
                    context,
                    ChannelId::PiezoSpool,
                    FailureCategory::PiezoSpool,
                    &error,
                )?;
            }
            Ok(())
        } else {
            let storage = self.storage_mut()?;
            storage.finish_piezo_spool(handle)
        };
        if let Err(error) = spool_finish
            && !self.piezo_spool_failed
        {
            self.piezo_spool_failed = true;
            if let Some(core) = self.core.as_mut() {
                core.channels_mut().latch_failure(
                    ChannelId::PiezoSpool,
                    FailureCategory::PiezoSpool,
                    error.to_string(),
                );
            }
            emit(
                context,
                AcquisitionTraceEvent::Channel {
                    channel: AcquisitionChannel::PiezoSpool,
                    health: AcquisitionChannelHealth::Failed,
                },
            )?;
        }
        if fault == Some(AcquisitionFault::StorageRawFailure) {
            let storage = self.storage_mut()?;
            storage.inject_vfs_fault(
                VfsOperation::SyncFile,
                Some(RAW_PATH),
                1,
                FaultOutcome::IoError {
                    class: IoErrorClass::Uncategorized,
                },
            )?;
        }
        let completed_unix_ns = EPOCH_UNIX_BASE_NS.saturating_add(now_ns);
        let raw_receipt = {
            let storage = self.storage_mut()?;
            let receipt = storage.finish_raw(handle, None, completed_unix_ns);
            storage.clear_vfs_faults();
            receipt
        };
        let raw_complete_receipt = raw_receipt.complete && raw_receipt.failure.is_none();
        let raw_blocks_admitted_receipt = raw_receipt.blocks_admitted;
        let raw_blocks_written_receipt = raw_receipt.blocks_written;
        let raw_bytes_written_receipt = raw_receipt.bytes_written;
        let raw_failure_message = raw_receipt.failure.as_ref().map(ToString::to_string);
        self.raw_blocks_final_written = raw_blocks_written_receipt;
        self.raw_bytes_final_written = raw_bytes_written_receipt;
        let now = MonoTime::from_nanoseconds(now_ns);
        {
            let Some(core) = self.core.as_mut() else {
                return Err(SimulationError::Invariant { code: 20 });
            };
            let completion = if raw_complete_receipt {
                RawRecordingCompletion::complete(
                    epoch,
                    raw_blocks_admitted_receipt,
                    raw_blocks_written_receipt,
                    raw_bytes_written_receipt,
                    now,
                )
            } else if let Some(reason) = raw_failure_message.as_deref() {
                RawRecordingCompletion::failed(
                    epoch,
                    raw_blocks_admitted_receipt,
                    raw_blocks_written_receipt,
                    raw_bytes_written_receipt,
                    reason,
                    now,
                )
            } else {
                RawRecordingCompletion::incomplete(
                    epoch,
                    raw_blocks_admitted_receipt,
                    raw_blocks_written_receipt,
                    raw_bytes_written_receipt,
                    now,
                )
            };
            core.complete_raw_recording(completion);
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
            let mut cleanup_errors = Vec::new();
            {
                let storage = self.storage_mut()?;
                if let Err(error) = storage.mark_mcap_incomplete(handle, message) {
                    cleanup_errors.push((
                        ChannelId::DerivedMcap,
                        FailureCategory::RecordingDerivedOutput,
                        error,
                    ));
                }
                if let Err(error) = storage.abandon_mcap(handle, message) {
                    cleanup_errors.push((
                        ChannelId::DerivedMcap,
                        FailureCategory::RecordingDerivedOutput,
                        error,
                    ));
                }
            }
            for (channel, category, error) in cleanup_errors {
                self.note_storage_cleanup_failure(context, channel, category, &error)?;
            }
            if raw_complete_receipt {
                self.recover_derived_from_raw(context, epoch, handle, completed_unix_ns)?;
            } else if let Some(core) = self.core.as_mut() {
                core.complete_derived_recording(epoch, 0, 0, 0, 0, Some(message));
                core.stats_mut()
                    .derived
                    .derivation_failed(DerivedOutputFailure::recovery(message));
            }
        } else {
            if fault == Some(AcquisitionFault::StorageMcapFinishFailure) {
                let storage = self.storage_mut()?;
                storage.inject_vfs_fault(
                    VfsOperation::Write,
                    Some(RECORDING_PATH),
                    1,
                    FaultOutcome::IoError {
                        class: IoErrorClass::Uncategorized,
                    },
                )?;
            }
            let finish_result = {
                let storage = self.storage_mut()?;
                let result = storage.finish_mcap(handle, completed_unix_ns);
                storage.clear_vfs_faults();
                result
            };
            match finish_result {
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
                    let mut cleanup_errors = Vec::new();
                    {
                        let storage = self.storage_mut()?;
                        if let Err(error) = storage.mark_mcap_incomplete(handle, &message) {
                            cleanup_errors.push((
                                ChannelId::DerivedMcap,
                                FailureCategory::RecordingDerivedOutput,
                                error,
                            ));
                        }
                        if let Err(error) =
                            storage.abandon_mcap(handle, "derived MCAP finalization failed")
                        {
                            cleanup_errors.push((
                                ChannelId::DerivedMcap,
                                FailureCategory::RecordingDerivedOutput,
                                error,
                            ));
                        }
                    }
                    for (channel, category, error) in cleanup_errors {
                        self.note_storage_cleanup_failure(context, channel, category, &error)?;
                    }
                    if raw_complete_receipt {
                        if fault == Some(AcquisitionFault::StorageMcapFinishFailure) {
                            let storage = self.storage_mut()?;
                            storage.inject_vfs_fault(
                                VfsOperation::CreateFile,
                                Some(RECORDING_PATH),
                                1,
                                FaultOutcome::IoError {
                                    class: IoErrorClass::Uncategorized,
                                },
                            )?;
                        }
                        self.recover_derived_from_raw(context, epoch, handle, completed_unix_ns)?;
                        {
                            let storage = self.storage_mut()?;
                            storage.clear_vfs_faults();
                        }
                    } else if let Some(core) = self.core.as_mut() {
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
            core.ledger().verify_trial(epoch).map_err(|source| {
                SimulationError::InvariantSource {
                    code: 193,
                    source: SimulationCause::LedgerViolation(source),
                }
            })?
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
        self.storage_ref()?
            .verify_artifacts(raw_complete, derived_complete)?;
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
        self.stop_piezo(context)?;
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
            .map_err(|source| SimulationError::InvariantSource {
                code: 3,
                source: SimulationCause::HotPixelGeometry(source),
            })?;
        let preview_settings = PreviewSettings {
            accumulation_ms: ACCUMULATION_MS,
            target_fps: TARGET_FPS,
            paused: false,
            generation: 0,
            ..Default::default()
        };
        let geometry = SensorGeometry::new(SENSOR_WIDTH, SENSOR_HEIGHT).map_err(|source| {
            SimulationError::InvariantSource {
                code: 4,
                source: SimulationCause::SensorGeometry(source),
            }
        })?;
        let pipeline = PreviewPipeline::new(
            geometry,
            preview_settings.clone(),
            SimPreviewRenderer::new(),
            MonoTime::ZERO,
        )
        .map_err(|source| SimulationError::InvariantSource {
            code: 5,
            source: SimulationCause::Preview(source),
        })?;
        self.preview = Some(pipeline);
        self.core = Some(AcquisitionCore::new(hot_pixel, preview_settings));
        let storage =
            VfsRecordingStorage::new().map_err(|source| SimulationError::InvariantSource {
                code: 2,
                source: SimulationCause::StorageLimits(source),
            })?;
        self.storage = Some(storage);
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
        let Some(summary) = self.summary else {
            return Err(SimulationError::Invariant { code: 202 });
        };
        let Some(core) = self.core.as_ref() else {
            return Err(SimulationError::Invariant { code: 201 });
        };
        let preview_skipped = self
            .preview
            .as_ref()
            .map_or(0, |preview| preview.stats().skipped_batches);
        let storage = self.storage_ref()?;
        let accounting = storage.vfs.accounting();
        let (raw_durable, derived_durable, derived_markers_present) = storage.artifact_health();
        let mut output = String::new();
        push_output_line(&mut output, format_args!("capture-sim-output 1"));
        push_output_line(&mut output, format_args!("scenario=acquisition_recording"));
        push_output_line(&mut output, format_args!("seed={}", self.seed.value()));
        push_output_line(
            &mut output,
            format_args!("camera_opens={}", self.camera_opens),
        );
        push_output_line(
            &mut output,
            format_args!("camera_reconnects={}", self.camera_reconnects),
        );
        push_output_line(
            &mut output,
            format_args!("camera_retries={}", self.camera_retries),
        );
        push_output_line(
            &mut output,
            format_args!("camera_topology_closes={}", self.camera_topology_closes),
        );
        push_output_line(
            &mut output,
            format_args!("camera_ambiguities={}", self.camera_ambiguities),
        );
        push_output_line(
            &mut output,
            format_args!(
                "camera_ambiguity_resolutions={}",
                self.camera_ambiguity_resolutions
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "camera_ambiguity_rejections={}",
                self.camera_ambiguity_rejections
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "camera_stale_probes_rejected={}",
                self.camera_stale_probes_rejected
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "camera_retry_deadline_noops={}",
                self.camera_retry_deadline_noops
            ),
        );
        push_output_line(
            &mut output,
            format_args!("camera_retry_backoff_ns={}", self.camera_retry_backoff_ns),
        );
        push_output_line(
            &mut output,
            format_args!("config_readbacks={}", self.config_readbacks),
        );
        push_output_line(
            &mut output,
            format_args!("session_reopens={}", self.session_reopens),
        );
        push_output_line(
            &mut output,
            format_args!("start_rejections={}", self.start_rejections),
        );
        push_output_line(
            &mut output,
            format_args!("clock_regressions={}", self.clock_regressions),
        );
        push_output_line(
            &mut output,
            format_args!("invalid_batches={}", self.invalid_batches),
        );
        push_output_line(
            &mut output,
            format_args!("decode_errors={}", self.decode_errors),
        );
        push_output_line(
            &mut output,
            format_args!("protocol_overflows={}", self.protocol_overflows),
        );
        push_output_line(
            &mut output,
            format_args!("hot_pixel_candidates={}", self.hot_pixel_candidates),
        );
        push_output_line(
            &mut output,
            format_args!("hot_pixel_packet_bytes={}", self.hot_pixel_packet_bytes),
        );
        push_output_line(
            &mut output,
            format_args!("preview_frames={}", self.preview_frames),
        );
        push_output_line(
            &mut output,
            format_args!("preview_skipped={preview_skipped}"),
        );
        push_output_line(
            &mut output,
            format_args!(
                "preview_failures_recovered={}",
                self.preview_failures_recovered
            ),
        );
        push_output_line(
            &mut output,
            format_args!("rerun_sampled_events={}", core.rerun().sampled_events()),
        );
        push_output_line(
            &mut output,
            format_args!("rerun_skipped_batches={}", core.rerun().skipped_batches()),
        );
        push_output_line(
            &mut output,
            format_args!("rerun_failures_recovered={}", self.rerun_failures_recovered),
        );
        push_output_line(
            &mut output,
            format_args!("faults_applied={}", self.faults_applied),
        );
        push_output_line(
            &mut output,
            format_args!("faults_observed={}", self.faults_observed),
        );
        push_output_line(
            &mut output,
            format_args!("faults_recovered={}", self.faults_recovered),
        );
        push_output_line(
            &mut output,
            format_args!("storage_injected_faults={}", accounting.injected_faults),
        );
        push_output_line(
            &mut output,
            format_args!("storage_operations={}", accounting.operations),
        );
        push_output_line(
            &mut output,
            format_args!("storage_open_handles={}", accounting.open_handles),
        );
        push_output_line(
            &mut output,
            format_args!(
                "camera_decoded_blocks={}",
                self.camera_decoder.decoded_blocks
            ),
        );
        push_output_line(
            &mut output,
            format_args!("camera_polled_events={}", self.camera_runtime.polled_events),
        );
        push_output_line(
            &mut output,
            format_args!(
                "camera_configuration_updates={}",
                self.camera_runtime.configuration_updates
            ),
        );
        push_output_line(
            &mut output,
            format_args!("piezo_waits={}", self.piezo_waiter.waits()),
        );
        push_output_line(
            &mut output,
            format_args!("piezo_waited_ns={}", self.piezo_waiter.waited_ns()),
        );
        push_output_line(
            &mut output,
            format_args!("piezo_link_writes={}", self.piezo_link.write_count()),
        );
        push_output_line(
            &mut output,
            format_args!("queue_overflow_aborts={}", self.queue_overflow_aborts),
        );
        push_output_line(
            &mut output,
            format_args!("admitted_events={}", summary.events_admitted),
        );
        push_output_line(
            &mut output,
            format_args!("admitted_triggers={}", summary.triggers_admitted),
        );
        push_output_line(
            &mut output,
            format_args!("admitted_piezo={}", summary.piezo_samples_admitted),
        );
        push_output_line(
            &mut output,
            format_args!("derived_events={}", summary.mcap_events_written),
        );
        push_output_line(
            &mut output,
            format_args!("derived_triggers={}", summary.mcap_triggers_written),
        );
        push_output_line(
            &mut output,
            format_args!("derived_piezo={}", summary.mcap_piezo_written),
        );
        push_output_line(
            &mut output,
            format_args!("raw_blocks_admitted={}", summary.raw_blocks_admitted),
        );
        push_output_line(
            &mut output,
            format_args!("raw_blocks_written={}", self.raw_blocks_final_written),
        );
        push_output_line(
            &mut output,
            format_args!("raw_bytes_admitted={}", summary.raw_bytes_admitted),
        );
        push_output_line(
            &mut output,
            format_args!("raw_bytes_written={}", self.raw_bytes_final_written),
        );
        push_output_line(
            &mut output,
            format_args!("raw_complete={}", u64::from(self.raw_complete)),
        );
        push_output_line(
            &mut output,
            format_args!("derived_complete={}", u64::from(self.derived_complete)),
        );
        push_output_line(
            &mut output,
            format_args!(
                "recording_lifecycle={}",
                recording_lifecycle_name(core.stats().lifecycle())
            ),
        );
        push_output_line(
            &mut output,
            format_args!("raw_phase={}", raw_phase_name(core.stats().raw.phase())),
        );
        push_output_line(
            &mut output,
            format_args!(
                "derived_phase={}",
                core.stats().derived.phase.summary_label()
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "derived_recovery_attempts={}",
                core.stats().derived.recovery_attempts
            ),
        );
        push_output_line(
            &mut output,
            format_args!("raw_durable={}", u64::from(raw_durable)),
        );
        push_output_line(
            &mut output,
            format_args!("derived_durable={}", u64::from(derived_durable)),
        );
        push_output_line(
            &mut output,
            format_args!("derived_markers_present={derived_markers_present}"),
        );
        push_output_line(
            &mut output,
            format_args!("failed_channels={}", self.failed_channels),
        );
        let failed_names = ChannelId::ALL
            .iter()
            .filter(|channel| core.channels().is_failed(**channel))
            .map(|channel| channel_trace(*channel).name())
            .collect::<Vec<_>>()
            .join(",");
        push_output_line(
            &mut output,
            format_args!("failed_channel_names={failed_names}"),
        );
        push_output_line(
            &mut output,
            format_args!("queue_pending_bytes={}", core.queue().pending_bytes()),
        );
        push_output_line(
            &mut output,
            format_args!("queue_items={}", core.queue().len()),
        );
        push_output_line(
            &mut output,
            format_args!("piezo_spool_samples={}", storage.spool_samples),
        );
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

#[cfg(test)]
mod tests {
    use super::{
        EPOCH_UNIX_BASE_NS, PIEZO_SPOOL_PATH, RAW_PATH, RECORDING_PATH, VfsRecordingStorage,
        device_info, recording_storage_cleanup_failure, storage_failure,
    };
    use crate::storage::{
        FaultOutcome, FinalizationError, FinalizationErrorKind, FinalizationStage, IoErrorClass,
        PathError, StorageError, VfsOperation, VfsPath,
    };
    use native_acquisition::{
        CameraModelId, RawEvidenceDerivationError, RawStorageAbort, RecordingStorage,
        RecordingStorageError, RecordingStorageFailure, RecordingStorageHandle,
        RecordingStorageOperation, RecordingStorageRequest,
    };
    use native_stream_types::NativeRecordingConfiguration;

    fn storage_request(recording_path: &str, raw_path: &str) -> RecordingStorageRequest {
        RecordingStorageRequest {
            recording_path: recording_path.to_owned(),
            raw_path: raw_path.to_owned(),
            info: device_info(),
            model: CameraModelId::new("prophesee_evk4"),
            configuration: NativeRecordingConfiguration::default(),
        }
    }

    fn finalization_source(
        error: &RecordingStorageError,
    ) -> Result<&FinalizationError, Box<dyn std::error::Error>> {
        let source = error
            .downcast_source::<FinalizationError>()
            .ok_or_else(|| std::io::Error::other(format!("missing finalization source: {error}")))?;
        Ok(source)
    }

    #[test]
    fn recording_storage_reports_typed_cleanup_failures_and_source_chains()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut storage = VfsRecordingStorage::new()?;
        let handle = storage.create_recording(&storage_request(RECORDING_PATH, RAW_PATH))?;

        let invalid_path = storage
            .remove_piezo_spool("a/../trial.mcap")
            .expect_err("invalid spool path must fail");
        assert_eq!(
            invalid_path.operation(),
            RecordingStorageOperation::RemovePiezoSpool
        );
        let RecordingStorageFailure::InvalidPath { path, source } = invalid_path.failure() else {
            return Err(std::io::Error::other("expected typed invalid path failure").into());
        };
        assert_eq!(path, "a/../trial.mcap");
        assert_eq!(source.downcast_ref::<PathError>(), Some(&PathError::ParentComponent));

        let unknown_handle_error = storage
            .mark_mcap_incomplete(RecordingStorageHandle::new(999), "missing")
            .expect_err("unknown handle must fail");
        assert_eq!(
            unknown_handle_error.operation(),
            RecordingStorageOperation::MarkMcapIncomplete
        );
        assert!(matches!(
            unknown_handle_error.failure(),
            RecordingStorageFailure::UnknownHandle { handle: missing }
                if missing.raw() == 999
        ));

        storage.inject_vfs_fault(
            VfsOperation::RemoveFile,
            Some(PIEZO_SPOOL_PATH),
            1,
            FaultOutcome::IoError {
                class: IoErrorClass::PermissionDenied,
            },
        )?;
        let remove_error = storage
            .remove_piezo_spool(RECORDING_PATH)
            .expect_err("spool removal fault must be returned");
        storage.clear_vfs_faults();
        assert_eq!(
            remove_error.operation(),
            RecordingStorageOperation::RemovePiezoSpool
        );
        assert!(matches!(
            remove_error.failure(),
            RecordingStorageFailure::Finalization { .. }
        ));
        let finalization = finalization_source(&remove_error)?;
        assert_eq!(finalization.stage, FinalizationStage::Cleanup);
        assert!(matches!(
            &finalization.cause,
            Some(StorageError::Io {
                operation: VfsOperation::RemoveFile,
                class: IoErrorClass::PermissionDenied,
                ..
            })
        ));

        storage.mark_mcap_incomplete(handle, "derived MCAP failed")?;
        let finish_error = storage
            .finish_mcap(handle, EPOCH_UNIX_BASE_NS)
            .expect_err("marked incomplete MCAP must fail");
        assert_eq!(finish_error.operation(), RecordingStorageOperation::FinishMcap);
        assert!(matches!(
            finish_error.failure(),
            RecordingStorageFailure::McapMarkedIncomplete { reason }
                if reason == "derived MCAP failed"
        ));

        let derivation_error = storage
            .derive_mcap_from_raw(handle, 0)
            .expect_err("zero completion timestamp must fail");
        assert_eq!(
            derivation_error.operation(),
            RecordingStorageOperation::DeriveMcapFromRaw
        );
        assert!(matches!(
            derivation_error.failure(),
            RecordingStorageFailure::RawDerivation {
                source: RawEvidenceDerivationError::CompletionTimestampZero
            }
        ));
        Ok(())
    }

    #[test]
    fn piezo_spool_cleanup_methods_return_typed_failures_without_dropping_them()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut preserve_storage = VfsRecordingStorage::new()?;
        let preserve_handle =
            preserve_storage.create_recording(&storage_request(RECORDING_PATH, RAW_PATH))?;
        preserve_storage.open_piezo_spool(preserve_handle)?;
        preserve_storage.inject_vfs_fault(
            VfsOperation::SyncFile,
            Some(PIEZO_SPOOL_PATH),
            1,
            FaultOutcome::IoError {
                class: IoErrorClass::PermissionDenied,
            },
        )?;
        let preserve_error = preserve_storage
            .preserve_piezo_spool(preserve_handle)
            .expect_err("preserve sync fault must be returned");
        preserve_storage.clear_vfs_faults();
        assert_eq!(
            preserve_error.operation(),
            RecordingStorageOperation::PreservePiezoSpool
        );
        let preserve_finalization = finalization_source(&preserve_error)?;
        assert_eq!(
            preserve_finalization.stage,
            FinalizationStage::SyncArtifact
        );
        assert!(matches!(
            &preserve_finalization.cause,
            Some(StorageError::Io {
                operation: VfsOperation::SyncFile,
                class: IoErrorClass::PermissionDenied,
                ..
            })
        ));

        let mut discard_storage = VfsRecordingStorage::new()?;
        let discard_handle =
            discard_storage.create_recording(&storage_request(RECORDING_PATH, RAW_PATH))?;
        discard_storage.open_piezo_spool(discard_handle)?;
        discard_storage.inject_vfs_fault(
            VfsOperation::RemoveFile,
            Some(PIEZO_SPOOL_PATH),
            1,
            FaultOutcome::IoError {
                class: IoErrorClass::PermissionDenied,
            },
        )?;
        let discard_error = discard_storage
            .discard_piezo_spool(discard_handle)
            .expect_err("discard removal fault must be returned");
        discard_storage.clear_vfs_faults();
        assert_eq!(
            discard_error.operation(),
            RecordingStorageOperation::DiscardPiezoSpool
        );
        let discard_finalization = finalization_source(&discard_error)?;
        assert_eq!(discard_finalization.stage, FinalizationStage::Cleanup);
        assert!(matches!(
            &discard_finalization.cause,
            Some(StorageError::Io {
                operation: VfsOperation::RemoveFile,
                class: IoErrorClass::PermissionDenied,
                ..
            })
        ));
        discard_storage.discard_piezo_spool(discard_handle)?;
        let unknown_discard = discard_storage
            .discard_piezo_spool(RecordingStorageHandle::new(404))
            .expect_err("unknown handle must fail");
        assert_eq!(
            unknown_discard.operation(),
            RecordingStorageOperation::DiscardPiezoSpool
        );
        assert!(matches!(
            unknown_discard.failure(),
            RecordingStorageFailure::UnknownHandle { handle: missing }
                if missing.raw() == 404
        ));
        Ok(())
    }

    #[test]
    fn cleanup_failure_preserves_primary_and_cleanup_typed_sources()
    -> Result<(), Box<dyn std::error::Error>> {
        let recording_path = VfsPath::parse(RECORDING_PATH)?;
        let spool_path = VfsPath::parse(PIEZO_SPOOL_PATH)?;
        let primary = storage_failure(
            RecordingStorageOperation::DeriveMcapFromRaw,
            FinalizationError::failure(
                FinalizationStage::WriteArtifact,
                FinalizationErrorKind::PreconditionFailed,
            )
            .with_destination(&recording_path),
        );
        let cleanup_error = FinalizationError::storage(
            FinalizationStage::Cleanup,
            StorageError::Io {
                operation: VfsOperation::RemoveFile,
                path: Some(spool_path),
                class: IoErrorClass::PermissionDenied,
            },
        )
        .with_destination(&recording_path);
        let combined = recording_storage_cleanup_failure(primary, cleanup_error);
        assert_eq!(
            combined.operation(),
            RecordingStorageOperation::DeriveMcapFromRaw
        );
        let RecordingStorageFailure::CleanupFailed {
            primary,
            cleanup,
            cleanup_operation,
        } = combined.failure()
        else {
            return Err(std::io::Error::other("expected cleanup failure").into());
        };
        assert_eq!(
            *cleanup_operation,
            RecordingStorageOperation::DeriveMcapFromRaw
        );
        let primary_finalization = match primary.as_ref() {
            RecordingStorageFailure::Finalization { source } => source
                .downcast_ref::<FinalizationError>()
                .ok_or_else(|| std::io::Error::other("missing primary source"))?,
            _ => return Err(std::io::Error::other("expected primary finalization").into()),
        };
        assert_eq!(primary_finalization.stage, FinalizationStage::WriteArtifact);
        assert_eq!(
            primary_finalization.kind,
            FinalizationErrorKind::PreconditionFailed
        );
        let cleanup_finalization = match cleanup.as_ref() {
            RecordingStorageFailure::Finalization { source } => source
                .downcast_ref::<FinalizationError>()
                .ok_or_else(|| std::io::Error::other("missing cleanup source"))?,
            _ => return Err(std::io::Error::other("expected cleanup finalization").into()),
        };
        assert_eq!(cleanup_finalization.stage, FinalizationStage::Cleanup);
        assert!(matches!(
            &cleanup_finalization.cause,
            Some(StorageError::Io {
                operation: VfsOperation::RemoveFile,
                class: IoErrorClass::PermissionDenied,
                ..
            })
        ));
        let text = combined.to_string();
        assert!(text.contains("write_artifact"));
        assert!(text.contains("cleanup failed"));
        assert!(text.contains("remove_file"));
        assert_eq!(
            combined
                .downcast_source::<FinalizationError>()
                .map(|error| error.stage),
            Some(FinalizationStage::WriteArtifact)
        );
        Ok(())
    }

    #[test]
    fn raw_storage_receipts_return_typed_failures_and_preserve_sources()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut storage = VfsRecordingStorage::new()?;
        let missing = storage.finish_raw(
            RecordingStorageHandle::new(555),
            None,
            EPOCH_UNIX_BASE_NS,
        );
        assert!(!missing.complete);
        let missing_failure = missing
            .failure
            .as_ref()
            .ok_or_else(|| std::io::Error::other("missing unknown-handle failure"))?;
        assert_eq!(missing_failure.operation(), RecordingStorageOperation::FinishRaw);
        assert!(matches!(
            missing_failure.failure(),
            RecordingStorageFailure::UnknownHandle { handle: missing }
                if missing.raw() == 555
        ));

        let handle = storage.create_recording(&storage_request(RECORDING_PATH, RAW_PATH))?;
        storage.inject_vfs_fault(
            VfsOperation::SyncFile,
            Some(RAW_PATH),
            1,
            FaultOutcome::IoError {
                class: IoErrorClass::Uncategorized,
            },
        )?;
        let failed = storage.finish_raw(handle, None, EPOCH_UNIX_BASE_NS);
        storage.clear_vfs_faults();
        assert!(!failed.complete);
        let failure = failed
            .failure
            .as_ref()
            .ok_or_else(|| std::io::Error::other("missing raw finalization failure"))?;
        assert_eq!(failure.operation(), RecordingStorageOperation::FinishRaw);
        let finalization = finalization_source(failure)?;
        assert_eq!(finalization.stage, FinalizationStage::SyncArtifact);
        assert!(matches!(
            &finalization.cause,
            Some(StorageError::Io {
                operation: VfsOperation::SyncFile,
                ..
            })
        ));
        let repeated = storage.finish_raw(handle, None, EPOCH_UNIX_BASE_NS);
        assert!(matches!(
            repeated
                .failure
                .as_ref()
                .map(|error| error.failure()),
            Some(RecordingStorageFailure::RawRecordingFinalized)
        ));

        let mut abort_storage = VfsRecordingStorage::new()?;
        let abort_handle =
            abort_storage.create_recording(&storage_request(RECORDING_PATH, RAW_PATH))?;
        let aborted = abort_storage.finish_raw(
            abort_handle,
            Some(RawStorageAbort::Operator),
            EPOCH_UNIX_BASE_NS,
        );
        assert!(!aborted.complete);
        let abort_failure = aborted
            .failure
            .as_ref()
            .ok_or_else(|| std::io::Error::other("missing abort failure"))?;
        assert_eq!(
            abort_failure.operation(),
            RecordingStorageOperation::FinishRaw
        );
        assert!(matches!(
            abort_failure.failure(),
            RecordingStorageFailure::RawRecordingAborted {
                abort: RawStorageAbort::Operator
            }
        ));
        Ok(())
    }
}
