use std::{
    collections::{BTreeMap, VecDeque},
    env,
    io::{self, BufWriter, Read, Write},
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use flatbuffers::{FlatBufferBuilder, UnionWIPOffset, VerifierOptions, WIPOffset};
use native_camera::{
    CameraOpenError, NativeCamera, NativeCameraModel, NativeConfigurationCallStatus,
    NativeConfigurationSubmission, NativeConfigurationTicket, NativeSensorConfiguration,
    open_camera, open_camera_with_configuration,
};
use native_preview::{LatestSlot, NativePreview, RetainedBytes};
use native_recording::NativeRecorder;
use native_stream_types::{
    MAX_NATIVE_BATCH_EVENTS, MAX_NATIVE_PREVIEW_EDGE, MAX_NATIVE_RECORDING_BYTES, NativeBatch,
    NativeDeviceInfo, NativePreviewFrame, NativeRecordingConfiguration,
};
use sha2::{Digest, Sha256};

mod wire {
    include!(concat!(env!("OUT_DIR"), "/capture_generated.rs"));
    pub use capture::wire::*;
}

const MAX_ENVELOPE_BYTES: usize = 4 * 1024 * 1024;
const MAX_CONTROL_PATH_BYTES: usize = 4096;
const OUTPUT_CONTROL_LIMIT: usize = 32;
const RECORDING_PENDING_BYTES_LIMIT: usize = MAX_NATIVE_RECORDING_BYTES / 4;
const RECORDER_START_CONFIGURATION_BYTES_LIMIT: usize =
    MAX_NATIVE_RECORDING_BYTES - RECORDING_PENDING_BYTES_LIMIT;
const RECORDER_QUEUE_CONTROL_LIMIT: usize = 64;
const RECORDER_QUEUE_FAILURE_RESERVE: usize = 3;
const RECORDING_BATCH_HANDOFF_OVERHEAD: usize =
    2 * std::mem::size_of::<RecorderInput>() + 2 * std::mem::size_of::<usize>();
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
const RERUN_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[path = "../capture_protocol/configuration.rs"]
mod configuration;
#[path = "../native_configuration.rs"]
mod native_configuration;

#[path = "../runtime_paths.rs"]
mod backend_paths;
#[path = "../native_rerun.rs"]
mod native_rerun;
#[cfg(test)]
#[path = "../native_capture_rerun_tests.rs"]
mod rerun_integration_tests;

extern "C" fn interrupt_handler(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

fn install_interrupt_handler() {
    unsafe {
        libc::signal(libc::SIGINT, interrupt_handler as libc::sighandler_t);
    }
}

#[derive(Default)]
struct AcquisitionStats {
    sensor_clock_us: u64,
    first_sensor_clock_us: Option<u64>,
    total_events: u64,
    positive_events: u64,
    negative_events: u64,
    session_events: u64,
    session_positive_events: u64,
    session_negative_events: u64,
    total_rate_hz: f64,
    positive_rate_hz: f64,
    negative_rate_hz: f64,
    backlog: u32,
    dropped_packets: u64,
    dropped_packets_available: bool,
    driver_status_available: bool,
    delivery_latency_ms: f64,
}

#[derive(Default)]
struct PreviewStats {
    sequence: u64,
    accumulation_ms: u32,
    fps: f64,
    paused: bool,
    skipped_batches: u64,
    processing_ms: f64,
}

#[derive(Clone)]
struct RecordingStats {
    phase: wire::RecordingPhase,
    path: Option<String>,
    bytes_written: u64,
    events_written: u64,
    triggers_written: u64,
    finalized: bool,
    error: Option<String>,
}

impl Default for RecordingStats {
    fn default() -> Self {
        Self {
            phase: wire::RecordingPhase::Idle,
            path: None,
            bytes_written: 0,
            events_written: 0,
            triggers_written: 0,
            finalized: false,
            error: None,
        }
    }
}

#[derive(Default)]
struct StreamStats {
    acquisition: AcquisitionStats,
    preview: PreviewStats,
    recording: RecordingStats,
    visualization: VisualizationStats,
}

#[derive(Clone)]
struct VisualizationStats {
    phase: wire::VisualizationPhase,
    sampled_events: u64,
    skipped_batches: u64,
    queue_bytes: usize,
    error: Option<String>,
}

impl Default for VisualizationStats {
    fn default() -> Self {
        Self {
            phase: wire::VisualizationPhase::Disabled,
            sampled_events: 0,
            skipped_batches: 0,
            queue_bytes: 0,
            error: None,
        }
    }
}

enum OutputItem {
    Packet(Vec<u8>),
    Diagnostics,
}

#[derive(Default)]
struct OutputState {
    critical: VecDeque<Vec<u8>>,
    recording_failure: Option<Vec<u8>>,
    recording_failure_reported: bool,
    diagnostics: bool,
    frame: Option<Vec<u8>>,
    closed: bool,
}

#[derive(Default)]
struct OutputBus {
    state: Mutex<OutputState>,
    changed: Condvar,
}

impl OutputBus {
    fn publish_recording_failure(&self, category: &str, message: &str) -> Result<(), String> {
        let mut state = self.state.lock().expect("output queue poisoned");
        if state.closed {
            return Err("worker output is closed".into());
        }
        if !state.recording_failure_reported {
            let bounded = message.chars().take(512).collect::<String>();
            state.recording_failure = Some(error_packet(category, &bounded));
            state.recording_failure_reported = true;
            self.changed.notify_one();
        }
        Ok(())
    }

    fn publish_critical(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self.state.lock().expect("output queue poisoned");
        if state.closed {
            return Err("worker output is closed".into());
        }
        if state.critical.len() >= OUTPUT_CONTROL_LIMIT {
            return Err("worker output control queue is full".into());
        }
        state.critical.push_back(packet);
        self.changed.notify_one();
        Ok(())
    }

    fn publish_terminal(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self.state.lock().expect("output queue poisoned");
        if state.closed {
            return Err("worker output is closed".into());
        }
        state.frame = None;
        state.diagnostics = false;
        if state.critical.len() >= OUTPUT_CONTROL_LIMIT {
            return Err("worker output control queue is full".into());
        }
        state.critical.push_back(packet);
        state.closed = true;
        self.changed.notify_all();
        Ok(())
    }

    fn publish_diagnostics(&self) {
        let mut state = self.state.lock().expect("output queue poisoned");
        if !state.closed {
            state.diagnostics = true;
            self.changed.notify_one();
        }
    }

    fn publish_frame(&self, packet: Vec<u8>) -> bool {
        let mut state = self.state.lock().expect("output queue poisoned");
        if state.closed {
            return false;
        }
        let replaced = state.frame.replace(packet).is_some();
        self.changed.notify_one();
        replaced
    }

    fn close(&self) {
        let mut state = self.state.lock().expect("output queue poisoned");
        state.closed = true;
        self.changed.notify_all();
    }

    fn wait_next(&self) -> Option<OutputItem> {
        let mut state = self.state.lock().expect("output queue poisoned");
        while state.recording_failure.is_none()
            && state.critical.is_empty()
            && !state.diagnostics
            && state.frame.is_none()
            && !state.closed
        {
            state = self.changed.wait(state).expect("output queue poisoned");
        }
        if let Some(packet) = state.recording_failure.take() {
            return Some(OutputItem::Packet(packet));
        }
        if let Some(packet) = state.critical.pop_front() {
            return Some(OutputItem::Packet(packet));
        }
        if let Some(packet) = state.frame.take() {
            return Some(OutputItem::Packet(packet));
        }
        if state.diagnostics {
            state.diagnostics = false;
            return Some(OutputItem::Diagnostics);
        }
        None
    }
}

#[derive(Clone)]
struct PreviewSettings {
    accumulation_ms: u32,
    paused: bool,
    generation: u64,
}

#[derive(Clone)]
struct PreviewInput {
    batch: Option<Arc<NativeBatch>>,
    settings: PreviewSettings,
}

impl RetainedBytes for PreviewInput {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(
            self.batch
                .as_ref()
                .map_or(0, |batch| batch.retained_bytes()),
        )
    }
}

enum RecorderInput {
    Start(PathBuf, NativeRecordingConfiguration),
    Batch(Arc<NativeBatch>),
    Stop,
    Abort(String),
    Shutdown,
}

enum RecorderItem {
    Input(RecorderInput),
}

struct RecorderQueueState {
    items: VecDeque<RecorderInput>,
    queued_bytes: usize,
    queued_configuration_bytes: usize,
    pending_control_operations: usize,
    admission_error: Option<String>,
    failure_reported: bool,
    closed: bool,
}

struct RecorderQueue {
    state: Mutex<RecorderQueueState>,
    changed: Condvar,
}

impl RecorderQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(RecorderQueueState {
                items: VecDeque::new(),
                queued_bytes: 0,
                queued_configuration_bytes: 0,
                pending_control_operations: 0,
                admission_error: None,
                failure_reported: false,
                closed: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn push_control(&self, input: RecorderInput) -> Result<(), String> {
        let mut state = self.state.lock().expect("recorder queue poisoned");
        if state.closed {
            return Err("recording queue is closed".into());
        }
        if matches!(&input, RecorderInput::Start(..))
            && let Some(error) = &state.admission_error
        {
            return Err(format!(
                "recording start rejected after queue failure: {error}"
            ));
        }
        let configuration_bytes = match &input {
            RecorderInput::Start(path, configuration) => {
                recorder_start_retained_bytes(path, configuration)
            }
            _ => 0,
        };
        if configuration_bytes
            > RECORDER_START_CONFIGURATION_BYTES_LIMIT
                .saturating_sub(state.queued_configuration_bytes)
        {
            return Err("recording start snapshots exceed the bounded queue budget".into());
        }
        let terminal_after_failure = state.admission_error.is_some()
            && matches!(&input, RecorderInput::Stop | RecorderInput::Shutdown)
            && state.pending_control_operations
                < RECORDER_QUEUE_CONTROL_LIMIT + RECORDER_QUEUE_FAILURE_RESERVE;
        if state.pending_control_operations >= RECORDER_QUEUE_CONTROL_LIMIT
            && !terminal_after_failure
        {
            return Err("recording control queue is full".into());
        }
        if matches!(
            &input,
            RecorderInput::Start(..)
                | RecorderInput::Stop
                | RecorderInput::Abort(_)
                | RecorderInput::Shutdown
        ) {
            state.pending_control_operations = state.pending_control_operations.saturating_add(1);
        }
        state.queued_configuration_bytes = state
            .queued_configuration_bytes
            .saturating_add(configuration_bytes);
        state.items.push_back(input);
        self.changed.notify_one();
        Ok(())
    }

    fn push_batch(&self, batch: Arc<NativeBatch>) -> Result<(), String> {
        let bytes = batch
            .retained_bytes()
            .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
        let mut state = self.state.lock().expect("recorder queue poisoned");
        if state.closed {
            return Err("recording queue is closed".into());
        }
        if let Some(error) = &state.admission_error {
            return Err(error.clone());
        }
        if bytes > RECORDING_PENDING_BYTES_LIMIT
            || state.queued_bytes.saturating_add(bytes) > RECORDING_PENDING_BYTES_LIMIT
        {
            let error = format!(
                "lossless recording pending data exceeded its {}-byte budget",
                RECORDING_PENDING_BYTES_LIMIT
            );
            state.admission_error = Some(error.clone());
            state.items.push_back(RecorderInput::Abort(error.clone()));
            state.pending_control_operations = state.pending_control_operations.saturating_add(1);
            self.changed.notify_one();
            return Err(error);
        }
        state.queued_bytes = state.queued_bytes.saturating_add(bytes);
        state.items.push_back(RecorderInput::Batch(batch));
        self.changed.notify_one();
        Ok(())
    }

    fn pending_bytes(&self) -> usize {
        self.state
            .lock()
            .expect("recorder queue poisoned")
            .queued_bytes
    }

    fn has_pending_control_operations(&self) -> bool {
        self.state
            .lock()
            .expect("recorder queue poisoned")
            .pending_control_operations
            != 0
    }

    fn complete_control_operation(&self) {
        let mut state = self.state.lock().expect("recorder queue poisoned");
        state.pending_control_operations = state.pending_control_operations.saturating_sub(1);
        self.changed.notify_all();
    }

    fn latch_failure(&self, error: String) -> (String, bool) {
        let mut state = self.state.lock().expect("recorder queue poisoned");
        let cause = state.admission_error.get_or_insert(error).clone();
        let report = !state.failure_reported;
        state.failure_reported = true;
        self.changed.notify_all();
        (cause, report)
    }

    fn take_unreported_failure(&self) -> Option<String> {
        let mut state = self.state.lock().expect("recorder queue poisoned");
        if state.failure_reported {
            return None;
        }
        let cause = state.admission_error.clone()?;
        state.failure_reported = true;
        Some(cause)
    }

    fn admission_failure(&self) -> Option<String> {
        self.state
            .lock()
            .expect("recorder queue poisoned")
            .admission_error
            .clone()
    }

    fn close(&self) {
        let mut state = self.state.lock().expect("recorder queue poisoned");
        state.closed = true;
        self.changed.notify_all();
    }

    fn wait_pop(&self) -> Option<RecorderItem> {
        let mut state = self.state.lock().expect("recorder queue poisoned");
        loop {
            if let Some(item) = state.items.pop_front() {
                match &item {
                    RecorderInput::Batch(batch) => {
                        state.queued_bytes = state.queued_bytes.saturating_sub(
                            batch
                                .retained_bytes()
                                .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD),
                        );
                    }
                    RecorderInput::Start(path, configuration) => {
                        state.queued_configuration_bytes = state
                            .queued_configuration_bytes
                            .saturating_sub(recorder_start_retained_bytes(path, configuration));
                    }
                    _ => {}
                }
                return Some(RecorderItem::Input(item));
            }
            if state.closed {
                return None;
            }
            state = self.changed.wait(state).expect("recorder queue poisoned");
        }
    }
}

#[derive(Clone, Debug)]
enum WorkerCommand {
    StartRecording(PathBuf, u32),
    StopRecording,
    PausePreview,
    ResumePreview,
    EnableRerun(Option<PathBuf>),
    DisableRerun,
    Configure(configuration::ConfigurationState),
    Shutdown,
    Unsupported(String),
    Fatal(String),
}

struct PendingSensorConfiguration {
    ticket: NativeConfigurationTicket,
    requested: configuration::ConfigurationState,
    previous: configuration::ConfigurationState,
}

fn finish_packet(
    builder: &mut FlatBufferBuilder<'_>,
    payload_type: wire::Payload,
    payload: WIPOffset<UnionWIPOffset>,
) -> Vec<u8> {
    let envelope = wire::Envelope::create(
        builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type,
            payload: Some(payload),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn ready_packet(info: &NativeDeviceInfo, sensor_clock_us: u64) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let name = builder.create_string(&info.name);
    let serial = builder.create_string(&info.serial);
    let device = wire::Device::create(
        &mut builder,
        &wire::DeviceArgs {
            name: Some(name),
            serial: Some(serial),
            width: info.width,
            height: info.height,
            error: None,
        },
    );
    let ready = wire::SessionReady::create(
        &mut builder,
        &wire::SessionReadyArgs {
            source: wire::Source::Camera,
            device: Some(device),
            sensor_clock_us,
        },
    );
    finish_packet(
        &mut builder,
        wire::Payload::SessionReady,
        ready.as_union_value(),
    )
}

fn configuration_state_packet(
    state: &configuration::ConfigurationState,
) -> Result<Vec<u8>, String> {
    configuration::encode_configuration_state(state)
        .map_err(|error| format!("could not encode native configuration state: {error:?}"))
}

fn device_capabilities_packet(
    capabilities: &configuration::Evk4DeviceCapabilities,
) -> Result<Vec<u8>, String> {
    configuration::encode_device_capabilities(capabilities)
        .map_err(|error| format!("could not encode native camera capabilities: {error:?}"))
}

fn sha256_hex(packet: &[u8]) -> String {
    let mut value = String::with_capacity(64);
    for byte in Sha256::digest(packet) {
        value.push_str(&format!("{byte:02x}"));
    }
    value
}

fn enum_metadata_name(value: impl std::fmt::Debug) -> String {
    let value = format!("{value:?}");
    let mut name = String::with_capacity(value.len() + 8);
    for character in value.chars() {
        if character.is_uppercase() {
            if !name.is_empty() {
                name.push('_');
            }
            name.push(character);
        } else {
            name.push(character.to_ascii_uppercase());
        }
    }
    name
}

fn recording_configuration_snapshot(
    state: Option<&configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
) -> Result<NativeRecordingConfiguration, String> {
    let state_packet = state.map(configuration_state_packet).transpose()?;
    if state_packet
        .as_ref()
        .is_some_and(|packet| packet.len() > MAX_ENVELOPE_BYTES)
        || capabilities_packet.is_some_and(|packet| packet.len() > MAX_ENVELOPE_BYTES)
    {
        return Err("recording configuration packet exceeds the 4 MiB envelope limit".into());
    }
    let acknowledged_shadow = state.is_some_and(|state| {
        state.current.is_some()
            && state.current_origin == wire::ValueOrigin::ApplicationShadow
            && state.acknowledged_request_id > 0
    });
    let mut metadata = BTreeMap::from([
        (
            "configuration_state_status".to_owned(),
            if state_packet.is_some() {
                "available"
            } else {
                "unavailable"
            }
            .to_owned(),
        ),
        (
            "configuration_state_sha256".to_owned(),
            state_packet
                .as_deref()
                .map(sha256_hex)
                .unwrap_or_else(|| "unavailable".to_owned()),
        ),
        (
            "configuration_state_missing_reason".to_owned(),
            if state_packet.is_some() {
                "not_applicable"
            } else {
                "not_available_at_recording_start"
            }
            .to_owned(),
        ),
        (
            "configuration_acknowledged_application_status".to_owned(),
            if acknowledged_shadow {
                "available"
            } else {
                "unavailable"
            }
            .to_owned(),
        ),
        (
            "device_capabilities_status".to_owned(),
            if capabilities_packet.is_some() {
                "available"
            } else {
                "unavailable"
            }
            .to_owned(),
        ),
        (
            "device_capabilities_sha256".to_owned(),
            capabilities_packet
                .map(sha256_hex)
                .unwrap_or_else(|| "unavailable".to_owned()),
        ),
        (
            "device_capabilities_missing_reason".to_owned(),
            if capabilities_packet.is_some() {
                "not_applicable"
            } else {
                "not_available_at_recording_start"
            }
            .to_owned(),
        ),
    ]);
    if let Some(state) = state {
        metadata.extend([
            (
                "configuration_session_generation".to_owned(),
                state.session_generation.to_string(),
            ),
            (
                "configuration_request_id".to_owned(),
                state.request_id.to_string(),
            ),
            (
                "configuration_apply_status".to_owned(),
                enum_metadata_name(state.apply_status),
            ),
            (
                "configuration_acknowledged_request_id".to_owned(),
                state.acknowledged_request_id.to_string(),
            ),
            (
                "configuration_readback_mode".to_owned(),
                enum_metadata_name(state.readback_mode),
            ),
            (
                "configuration_current_origin".to_owned(),
                enum_metadata_name(state.current_origin),
            ),
            (
                "configuration_applied_origin".to_owned(),
                enum_metadata_name(state.applied_origin),
            ),
            (
                "configuration_recording_phase".to_owned(),
                enum_metadata_name(state.recording.phase),
            ),
            (
                "configuration_sensor_policy".to_owned(),
                enum_metadata_name(state.recording.sensor_configuration_policy),
            ),
        ]);
    }
    let mut attachments = Vec::with_capacity(2);
    if let Some(packet) = state_packet {
        attachments.push((
            "configuration-state.pcapmsg".to_owned(),
            "application/x-flatbuffers".to_owned(),
            packet,
        ));
    }
    if let Some(packet) = capabilities_packet {
        attachments.push((
            "device-capabilities.pcapmsg".to_owned(),
            "application/x-flatbuffers".to_owned(),
            packet.to_vec(),
        ));
    }
    Ok(NativeRecordingConfiguration {
        attachments,
        metadata: metadata.into_iter().collect(),
    })
}

fn recorder_start_retained_bytes(
    path: &std::path::Path,
    configuration: &NativeRecordingConfiguration,
) -> usize {
    std::mem::size_of::<NativeRecordingConfiguration>()
        .saturating_add(path.as_os_str().len())
        .saturating_add(
            configuration
                .attachments
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, String, Vec<u8>)>()),
        )
        .saturating_add(
            configuration
                .metadata
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, String)>()),
        )
        .saturating_add(
            configuration
                .attachments
                .iter()
                .fold(0usize, |bytes, item| {
                    bytes
                        .saturating_add(item.0.capacity())
                        .saturating_add(item.1.capacity())
                        .saturating_add(item.2.capacity())
                }),
        )
        .saturating_add(configuration.metadata.iter().fold(0usize, |bytes, item| {
            bytes
                .saturating_add(item.0.capacity())
                .saturating_add(item.1.capacity())
        }))
}

fn error_packet(category: &str, message: &str) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let category = builder.create_string(category);
    let message = builder.create_string(message);
    let error = wire::SessionError::create(
        &mut builder,
        &wire::SessionErrorArgs {
            category: Some(category),
            message: Some(message),
        },
    );
    finish_packet(
        &mut builder,
        wire::Payload::SessionError,
        error.as_union_value(),
    )
}

fn finished_packet(total_events: u64, elapsed_seconds: f64, error: Option<&str>) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let error = error.map(|message| builder.create_string(message));
    let finished = wire::SessionFinished::create(
        &mut builder,
        &wire::SessionFinishedArgs {
            total_events,
            elapsed_seconds,
            error,
        },
    );
    finish_packet(
        &mut builder,
        wire::Payload::SessionFinished,
        finished.as_union_value(),
    )
}

fn frame_packet(frame: &NativePreviewFrame, sequence: u64) -> Result<Vec<u8>, String> {
    let pixel_count = (frame.width as usize)
        .checked_mul(frame.height as usize)
        .ok_or_else(|| "preview frame dimensions overflow".to_owned())?;
    if frame.width == 0
        || frame.height == 0
        || frame.width > MAX_NATIVE_PREVIEW_EDGE
        || frame.height > MAX_NATIVE_PREVIEW_EDGE
        || frame.sensor_width == 0
        || frame.sensor_height == 0
        || frame.width > frame.sensor_width
        || frame.height > frame.sensor_height
        || pixel_count != frame.pixels.len()
        || frame.pixels.iter().any(|pixel| *pixel > 2)
    {
        return Err("preview produced a frame outside the capture protocol bounds".into());
    }
    let mut builder = FlatBufferBuilder::new();
    let pixels = builder.create_vector(&frame.pixels);
    let value = wire::Frame::create(
        &mut builder,
        &wire::FrameArgs {
            sequence,
            width: frame.width,
            height: frame.height,
            sensor_width: frame.sensor_width,
            sensor_height: frame.sensor_height,
            sensor_clock_us: frame.sensor_clock_us,
            pixels: Some(pixels),
        },
    );
    let packet = finish_packet(&mut builder, wire::Payload::Frame, value.as_union_value());
    if packet.len() > MAX_ENVELOPE_BYTES + std::mem::size_of::<u32>() {
        return Err("preview frame exceeds the capture protocol envelope limit".into());
    }
    Ok(packet)
}

fn diagnostics_packet(stats: &StreamStats, recording_queue_bytes: usize) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let acquisition = wire::AcquisitionDiagnostics::create(
        &mut builder,
        &wire::AcquisitionDiagnosticsArgs {
            sensor_clock_us: stats.acquisition.sensor_clock_us,
            total_events: stats.acquisition.total_events,
            positive_events: stats.acquisition.positive_events,
            negative_events: stats.acquisition.negative_events,
            total_rate_hz: stats.acquisition.total_rate_hz,
            positive_rate_hz: stats.acquisition.positive_rate_hz,
            negative_rate_hz: stats.acquisition.negative_rate_hz,
            backlog: stats.acquisition.backlog,
            dropped_packets: stats.acquisition.dropped_packets,
            dropped_packets_available: stats.acquisition.dropped_packets_available,
            delivery_latency_ms: stats.acquisition.delivery_latency_ms,
            driver_status_available: stats.acquisition.driver_status_available,
        },
    );
    let recording_path = stats
        .recording
        .path
        .as_deref()
        .map(|path| builder.create_string(path));
    let recording_error = stats
        .recording
        .error
        .as_deref()
        .map(|message| builder.create_string(message));
    let recording = wire::RecordingDiagnostics::create(
        &mut builder,
        &wire::RecordingDiagnosticsArgs {
            phase: stats.recording.phase,
            path: recording_path,
            bytes_written: stats.recording.bytes_written,
            events_written: stats.recording.events_written,
            triggers_written: stats.recording.triggers_written,
            queue_bytes: recording_queue_bytes.min(u64::MAX as usize) as u64,
            finalized: stats.recording.finalized,
            error: recording_error,
        },
    );
    let preview = wire::PreviewDiagnostics::create(
        &mut builder,
        &wire::PreviewDiagnosticsArgs {
            sequence: stats.preview.sequence,
            fps: stats.preview.fps,
            accumulation_ms: stats.preview.accumulation_ms,
            paused: stats.preview.paused,
            skipped_batches: stats.preview.skipped_batches,
            processing_ms: stats.preview.processing_ms,
        },
    );
    let visualization_error = stats
        .visualization
        .error
        .as_deref()
        .map(|message| builder.create_string(message));
    let visualization = wire::VisualizationDiagnostics::create(
        &mut builder,
        &wire::VisualizationDiagnosticsArgs {
            phase: stats.visualization.phase,
            sampled_events: stats.visualization.sampled_events,
            skipped_batches: stats.visualization.skipped_batches,
            queue_bytes: stats.visualization.queue_bytes.min(u64::MAX as usize) as u64,
            error: visualization_error,
        },
    );
    let diagnostics = wire::Diagnostics::create(
        &mut builder,
        &wire::DiagnosticsArgs {
            acquisition: Some(acquisition),
            recording: Some(recording),
            preview: Some(preview),
            visualization: Some(visualization),
        },
    );
    finish_packet(
        &mut builder,
        wire::Payload::Diagnostics,
        diagnostics.as_union_value(),
    )
}

fn output_writer(
    bus: Arc<OutputBus>,
    stats: Arc<Mutex<StreamStats>>,
    recorder_queue: Arc<RecorderQueue>,
) -> thread::JoinHandle<io::Result<()>> {
    thread::spawn(move || {
        let stdout = io::stdout();
        let mut output = BufWriter::new(stdout.lock());
        while let Some(item) = bus.wait_next() {
            let packet = match item {
                OutputItem::Packet(packet) => packet,
                OutputItem::Diagnostics => {
                    let snapshot = stats.lock().expect("worker stats poisoned");
                    diagnostics_packet(&snapshot, recorder_queue.pending_bytes())
                }
            };
            if packet.len() < 8 || packet.len() > MAX_ENVELOPE_BYTES + std::mem::size_of::<u32>() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "worker attempted to write an invalid protocol packet size",
                ));
            }
            output.write_all(&packet)?;
            output.flush()?;
        }
        output.flush()
    })
}

fn decode_control(packet: &[u8]) -> Result<WorkerCommand, String> {
    if packet.len() < 8 || packet.len() > MAX_ENVELOPE_BYTES + std::mem::size_of::<u32>() {
        return Err("control packet length is outside the version 1 bounds".into());
    }
    let declared = u32::from_le_bytes(packet[..4].try_into().unwrap()) as usize;
    if declared != packet.len() - 4 {
        return Err("control packet size prefix does not match its payload".into());
    }
    if !flatbuffers::buffer_has_identifier(packet, "PCAP", true) {
        return Err("control packet identifier is not PCAP".into());
    }
    let envelope =
        wire::size_prefixed_root_as_envelope_with_opts(&VerifierOptions::default(), packet)
            .map_err(|error| format!("invalid control FlatBuffer: {error}"))?;
    if envelope.version() != 1 {
        return Err(format!(
            "unsupported control protocol version {}",
            envelope.version()
        ));
    }
    if envelope.payload_type() == wire::Payload::ConfigurationState {
        return configuration::decode_configuration_state_request(packet)
            .map(WorkerCommand::Configure)
            .map_err(|error| format!("invalid camera configuration request: {error:?}"));
    }
    if envelope.payload_type() != wire::Payload::Command {
        return Ok(WorkerCommand::Unsupported(format!(
            "native live capture does not support {:?} control payloads",
            envelope.payload_type()
        )));
    }
    let command = envelope
        .payload_as_command()
        .ok_or_else(|| "command payload is missing".to_owned())?;
    let path = command.path().unwrap_or_default();
    if path.len() > MAX_CONTROL_PATH_BYTES {
        return Ok(WorkerCommand::Unsupported(format!(
            "recording path exceeds {MAX_CONTROL_PATH_BYTES} bytes"
        )));
    }
    match command.kind() {
        wire::CommandKind::StartRecording if !path.is_empty() => Ok(WorkerCommand::StartRecording(
            PathBuf::from(path),
            command.accumulation_ms(),
        )),
        wire::CommandKind::StartRecording => Ok(WorkerCommand::Unsupported(
            "recording start requires a destination path".into(),
        )),
        wire::CommandKind::StopRecording => Ok(WorkerCommand::StopRecording),
        wire::CommandKind::PausePreview => Ok(WorkerCommand::PausePreview),
        wire::CommandKind::ResumePreview => Ok(WorkerCommand::ResumePreview),
        wire::CommandKind::Shutdown => Ok(WorkerCommand::Shutdown),
        wire::CommandKind::EnableRerun => Ok(WorkerCommand::EnableRerun(
            (!path.is_empty()).then(|| PathBuf::from(path)),
        )),
        wire::CommandKind::DisableRerun => Ok(WorkerCommand::DisableRerun),
        other => Ok(WorkerCommand::Unsupported(format!(
            "unknown native control command {other:?}"
        ))),
    }
}

fn read_control_packet<R: Read>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut prefix = [0u8; 4];
    let mut read = 0;
    while read < prefix.len() {
        match reader.read(&mut prefix[read..])? {
            0 if read == 0 => return Ok(None),
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated size-prefixed control packet",
                ));
            }
            count => read += count,
        }
    }
    let length = u32::from_le_bytes(prefix) as usize;
    if !(8..=MAX_ENVELOPE_BYTES).contains(&length) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "control packet length is outside the version 1 bounds",
        ));
    }
    let mut packet = vec![0; length + prefix.len()];
    packet[..prefix.len()].copy_from_slice(&prefix);
    reader.read_exact(&mut packet[prefix.len()..])?;
    Ok(Some(packet))
}

fn start_control_reader(
    sender: SyncSender<WorkerCommand>,
    cancel: impl Fn() + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let stdin = io::stdin();
        let mut input = stdin.lock();
        loop {
            let command = match read_control_packet(&mut input) {
                Ok(Some(packet)) => match decode_control(&packet) {
                    Ok(command) => command,
                    Err(error) => WorkerCommand::Fatal(error),
                },
                Ok(None) => WorkerCommand::Shutdown,
                Err(error) => WorkerCommand::Fatal(error.to_string()),
            };
            let shutdown = matches!(command, WorkerCommand::Shutdown | WorkerCommand::Fatal(_));
            if sender.send(command).is_err() {
                return;
            }
            cancel();
            if shutdown {
                return;
            }
        }
    })
}

fn preview_dimensions(width: u32, height: u32) -> (u32, u32) {
    let maximum = width.max(height).max(1);
    if maximum <= MAX_NATIVE_PREVIEW_EDGE {
        return (width.max(1), height.max(1));
    }
    let scale = MAX_NATIVE_PREVIEW_EDGE as f64 / maximum as f64;
    (
        ((width as f64 * scale).round() as u32).max(1),
        ((height as f64 * scale).round() as u32).max(1),
    )
}

fn record_batch_stats(stats: &mut StreamStats, batch: &NativeBatch) {
    let event_count = batch.events.len() as u64;
    let positive = batch.events.iter().filter(|event| event.on).count() as u64;
    let negative = event_count.saturating_sub(positive);
    stats.acquisition.sensor_clock_us = batch.sensor_clock_us;
    stats.acquisition.first_sensor_clock_us = Some(
        stats
            .acquisition
            .first_sensor_clock_us
            .unwrap_or(batch.sensor_clock_us),
    );
    stats.acquisition.total_events = stats.acquisition.total_events.saturating_add(event_count);
    stats.acquisition.positive_events = stats.acquisition.positive_events.saturating_add(positive);
    stats.acquisition.negative_events = stats.acquisition.negative_events.saturating_add(negative);
    stats.acquisition.session_events = stats.acquisition.session_events.saturating_add(event_count);
    stats.acquisition.session_positive_events = stats
        .acquisition
        .session_positive_events
        .saturating_add(positive);
    stats.acquisition.session_negative_events = stats
        .acquisition
        .session_negative_events
        .saturating_add(negative);
    let span = batch.sensor_clock_us.saturating_sub(
        stats
            .acquisition
            .first_sensor_clock_us
            .unwrap_or(batch.sensor_clock_us),
    );
    if span > 0 {
        stats.acquisition.total_rate_hz =
            stats.acquisition.session_events as f64 * 1_000_000.0 / span as f64;
        stats.acquisition.positive_rate_hz =
            stats.acquisition.session_positive_events as f64 * 1_000_000.0 / span as f64;
        stats.acquisition.negative_rate_hz =
            stats.acquisition.session_negative_events as f64 * 1_000_000.0 / span as f64;
    }
    if let Some(health) = batch.health {
        stats.acquisition.delivery_latency_ms = health.delivery_latency_ms;
        stats.acquisition.backlog = u32::try_from(health.backlog_packets).unwrap_or(u32::MAX);
        stats.acquisition.dropped_packets = health.dropped_packets.unwrap_or(0);
        stats.acquisition.dropped_packets_available = health.dropped_packets.is_some();
        stats.acquisition.driver_status_available = true;
    } else {
        stats.acquisition.delivery_latency_ms = 0.0;
        stats.acquisition.backlog = 0;
        stats.acquisition.dropped_packets = 0;
        stats.acquisition.dropped_packets_available = false;
        stats.acquisition.driver_status_available = false;
    }
}

fn update_recording_stats(
    stats: &Arc<Mutex<StreamStats>>,
    queue: &Arc<RecorderQueue>,
    bus: &Arc<OutputBus>,
    update: impl FnOnce(&mut RecordingStats),
) {
    {
        let mut stats = stats.lock().expect("worker stats poisoned");
        update(&mut stats.recording);
    }
    bus.publish_diagnostics();
    let _ = queue.pending_bytes();
}

fn finish_recording(
    recorder: &mut Option<NativeRecorder>,
    stats: &Arc<Mutex<StreamStats>>,
    queue: &Arc<RecorderQueue>,
    bus: &Arc<OutputBus>,
    prior_error: Option<String>,
) {
    let Some(mut active) = recorder.take() else {
        return;
    };
    if let Some(error) = &prior_error {
        active.mark_incomplete(error.clone());
    }
    update_recording_stats(stats, queue, bus, |recording| {
        recording.phase = wire::RecordingPhase::Flushing;
    });
    let finalization = active.finalize();
    match finalization.result {
        Ok(receipt) => {
            let failed = prior_error.is_some();
            update_recording_stats(stats, queue, bus, move |recording| {
                recording.phase = if failed {
                    wire::RecordingPhase::Failed
                } else {
                    wire::RecordingPhase::Completed
                };
                recording.bytes_written = receipt.bytes_written;
                recording.events_written = receipt.events_written;
                recording.triggers_written = receipt.triggers_written;
                recording.finalized = !failed;
                recording.error = prior_error;
            });
        }
        Err(error) => {
            let message = match prior_error {
                Some(prior) if prior == error => prior,
                Some(prior) => format!("{prior}; {error}"),
                None => error,
            };
            let (_, report) = queue.latch_failure(message.clone());
            update_recording_stats(stats, queue, bus, |recording| {
                recording.phase = wire::RecordingPhase::Failed;
                recording.finalized = false;
                recording.events_written = finalization.stats.events_written;
                recording.triggers_written = finalization.stats.triggers_written;
                recording.bytes_written = finalization.stats.bytes_written;
                recording.error = Some(message.clone());
            });
            if report {
                let _ = bus.publish_recording_failure("recording_finish", &message);
            }
        }
    }
}

fn recorder_worker(
    info: NativeDeviceInfo,
    queue: Arc<RecorderQueue>,
    stats: Arc<Mutex<StreamStats>>,
    bus: Arc<OutputBus>,
) {
    let mut recorder: Option<NativeRecorder> = None;
    let mut current_path: Option<PathBuf> = None;
    while let Some(item) = queue.wait_pop() {
        match item {
            RecorderItem::Input(RecorderInput::Start(path, configuration)) => {
                if queue.admission_failure().is_some()
                    && stats.lock().expect("worker stats poisoned").recording.phase
                        == wire::RecordingPhase::Failed
                {
                    queue.complete_control_operation();
                    continue;
                }
                if recorder.is_some() {
                    let _ = bus.publish_critical(error_packet(
                        "recording_state",
                        "recording is already active",
                    ));
                    bus.publish_diagnostics();
                    queue.complete_control_operation();
                    continue;
                }
                update_recording_stats(&stats, &queue, &bus, |recording| {
                    recording.phase = wire::RecordingPhase::Starting;
                    recording.path = Some(path.to_string_lossy().into_owned());
                    recording.bytes_written = 0;
                    recording.events_written = 0;
                    recording.triggers_written = 0;
                    recording.finalized = false;
                    recording.error = None;
                });
                match NativeRecorder::start(&path, &info, Some(&configuration)) {
                    Ok(active) => {
                        current_path = Some(path);
                        recorder = Some(active);
                        update_recording_stats(&stats, &queue, &bus, |recording| {
                            recording.phase = wire::RecordingPhase::Recording;
                        });
                    }
                    Err(error) => {
                        let (message, report) = queue
                            .latch_failure(format!("could not start native recording: {error}"));
                        update_recording_stats(&stats, &queue, &bus, |recording| {
                            recording.phase = wire::RecordingPhase::Failed;
                            recording.finalized = false;
                            recording.error = Some(message.clone());
                        });
                        if report {
                            let _ = bus.publish_recording_failure("recording_start", &message);
                        }
                    }
                }
                queue.complete_control_operation();
            }
            RecorderItem::Input(RecorderInput::Batch(batch)) => {
                if let Some(active) = recorder.as_mut() {
                    match active.submit(batch) {
                        Ok(()) => {
                            if let Some(path) = current_path.as_ref() {
                                let bytes = std::fs::metadata(path)
                                    .map(|metadata| metadata.len())
                                    .unwrap_or(0);
                                stats
                                    .lock()
                                    .expect("worker stats poisoned")
                                    .recording
                                    .bytes_written = bytes;
                            }
                            bus.publish_diagnostics();
                        }
                        Err(error) => {
                            let (message, report) = queue.latch_failure(error);
                            finish_recording(
                                &mut recorder,
                                &stats,
                                &queue,
                                &bus,
                                Some(message.clone()),
                            );
                            if report {
                                let _ = bus.publish_recording_failure("recording_submit", &message);
                            }
                            current_path = None;
                        }
                    }
                }
            }
            RecorderItem::Input(RecorderInput::Stop) => {
                if recorder.is_none() {
                    if queue.admission_failure().is_some() {
                        queue.complete_control_operation();
                        continue;
                    }
                    let _ = bus.publish_critical(error_packet(
                        "recording_stop",
                        "recording stop rejected because no recording is active",
                    ));
                    bus.publish_diagnostics();
                    queue.complete_control_operation();
                    continue;
                }
                finish_recording(
                    &mut recorder,
                    &stats,
                    &queue,
                    &bus,
                    queue.admission_failure(),
                );
                current_path = None;
                queue.complete_control_operation();
            }
            RecorderItem::Input(RecorderInput::Abort(error)) => {
                finish_recording(&mut recorder, &stats, &queue, &bus, Some(error));
                current_path = None;
                queue.complete_control_operation();
            }
            RecorderItem::Input(RecorderInput::Shutdown) => {
                finish_recording(
                    &mut recorder,
                    &stats,
                    &queue,
                    &bus,
                    queue.admission_failure(),
                );
                queue.complete_control_operation();
                break;
            }
        }
    }
    if recorder.is_some() {
        finish_recording(
            &mut recorder,
            &stats,
            &queue,
            &bus,
            Some("recording worker stopped before an explicit stop".into()),
        );
    }
}

fn preview_worker(
    input: Arc<LatestSlot<PreviewInput>>,
    dimensions: (u32, u32),
    initial_accumulation_ms: u32,
    stats: Arc<Mutex<StreamStats>>,
    bus: Arc<OutputBus>,
) {
    let initial = match NativePreview::new(dimensions.0, dimensions.1, initial_accumulation_ms) {
        Ok(preview) => preview,
        Err(error) => {
            let message = format!("native preview could not initialize: {error}");
            let _ = bus.publish_critical(error_packet("preview_init", &message));
            return;
        }
    };
    let mut preview = initial;
    let mut generation = 0u64;
    let mut sequence = 0u64;
    let mut previous_frame_at = None;
    while let Some(work) = input.wait_take() {
        if work.settings.generation != generation {
            preview.reset();
            if let Err(error) = preview.set_accumulation_ms(work.settings.accumulation_ms) {
                input.close();
                publish_error(
                    &bus,
                    "preview_settings",
                    &format!("native preview settings failed: {error}"),
                );
                return;
            }
            generation = work.settings.generation;
        }
        {
            let mut status = stats.lock().expect("worker stats poisoned");
            status.preview.accumulation_ms = work.settings.accumulation_ms;
            status.preview.paused = work.settings.paused;
        }
        if work.settings.paused {
            bus.publish_diagnostics();
            continue;
        }
        let Some(batch) = work.batch else {
            bus.publish_diagnostics();
            continue;
        };
        let started = Instant::now();
        if let Err(error) = preview.update(&batch) {
            let message = format!("native preview update failed: {error}");
            let _ = bus.publish_critical(error_packet("preview_update", &message));
            input.close();
            return;
        }
        let frame = match preview.frame() {
            Ok(frame) => frame,
            Err(error) => {
                let message = format!("native preview frame failed: {error}");
                let _ = bus.publish_critical(error_packet("preview_frame", &message));
                input.close();
                return;
            }
        };
        sequence = sequence.saturating_add(1);
        let packet = match frame_packet(&frame, sequence) {
            Ok(packet) => packet,
            Err(error) => {
                let _ = bus.publish_critical(error_packet("preview_frame", &error));
                input.close();
                return;
            }
        };
        let fps = previous_frame_at
            .and_then(|previous: Instant| frame.received_at.checked_duration_since(previous))
            .filter(|duration| !duration.is_zero())
            .map(|duration| 1.0 / duration.as_secs_f64())
            .unwrap_or(0.0);
        previous_frame_at = Some(frame.received_at);
        {
            let mut status = stats.lock().expect("worker stats poisoned");
            status.preview.sequence = sequence;
            status.preview.fps = fps;
            status.preview.processing_ms = started.elapsed().as_secs_f64() * 1000.0;
        }
        if bus.publish_frame(packet) {
            let mut status = stats.lock().expect("worker stats poisoned");
            status.preview.skipped_batches = status.preview.skipped_batches.saturating_add(1);
        }
        bus.publish_diagnostics();
    }
}

fn update_preview_slot(
    slot: &LatestSlot<PreviewInput>,
    stats: &Arc<Mutex<StreamStats>>,
    bus: &Arc<OutputBus>,
    settings: &PreviewSettings,
    batch: Option<Arc<NativeBatch>>,
) {
    let input = PreviewInput {
        batch,
        settings: settings.clone(),
    };
    match slot.publish(input) {
        Ok(Some(replaced)) if replaced.batch.is_some() => {
            stats
                .lock()
                .expect("worker stats poisoned")
                .preview
                .skipped_batches += 1;
            bus.publish_diagnostics();
        }
        Ok(_) => {}
        Err(_) => {}
    }
}

fn publish_configuration_state(
    bus: &OutputBus,
    state: &configuration::ConfigurationState,
) -> Result<(), String> {
    bus.publish_critical(configuration_state_packet(state)?)
}

fn set_configuration_state_if_not_older(
    current: &mut Option<configuration::ConfigurationState>,
    response: &configuration::ConfigurationState,
) {
    let response_is_current_or_newer = current.as_ref().is_none_or(|state| {
        state.session_generation == response.session_generation
            && state.request_id <= response.request_id
    });
    if response_is_current_or_newer {
        *current = Some(response.clone());
    }
}

fn reconcile_configuration_submission_result(
    result: Result<Option<NativeConfigurationSubmission>, String>,
    camera_closed: bool,
    pending: &mut Option<PendingSensorConfiguration>,
    current: &mut Option<configuration::ConfigurationState>,
    bus: &OutputBus,
) -> Result<(), String> {
    match result {
        Ok(Some(submission)) => {
            let Some(pending_request) = pending.as_ref() else {
                publish_error(
                    bus,
                    "configuration_orphan_completion",
                    "native camera returned a configuration ticket with no request owner",
                );
                return Ok(());
            };
            let ticket_matches = pending_request.ticket == submission.ticket
                && pending_request.requested.session_generation
                    == submission.ticket.session_generation
                && pending_request.requested.request_id == submission.ticket.request_id
                && pending_request.previous.session_generation
                    == submission.ticket.session_generation;
            if !ticket_matches {
                publish_error(
                    bus,
                    "configuration_stale_completion",
                    "native camera returned a stale configuration ticket",
                );
                return Ok(());
            }
            let pending_request = pending.take().expect("matching configuration owner");
            let response = match submission.status {
                NativeConfigurationCallStatus::DriverCallReturned => {
                    native_configuration::driver_call_returned_state(
                        pending_request.requested,
                        &pending_request.previous,
                    )
                }
            };
            set_configuration_state_if_not_older(current, &response);
            publish_configuration_state(bus, &response)
        }
        Ok(None) => Ok(()),
        Err(error) if camera_closed => {
            if let Some(pending_request) = pending.take() {
                let response = native_configuration::failed_state(
                    pending_request.requested,
                    &pending_request.previous,
                    format!("camera acquisition closed before the SDK setter returned: {error}"),
                );
                set_configuration_state_if_not_older(current, &response);
                publish_configuration_state(bus, &response)?;
            }
            Ok(())
        }
        Err(error) => {
            publish_error(bus, "configuration_submission", &error);
            Ok(())
        }
    }
}

fn reconcile_configuration_submission(
    camera: &mut NativeCamera,
    pending: &mut Option<PendingSensorConfiguration>,
    current: &mut Option<configuration::ConfigurationState>,
    bus: &OutputBus,
) -> Result<(), String> {
    let result = camera.try_next_configuration_submission();
    let camera_closed = camera.is_closed();
    reconcile_configuration_submission_result(result, camera_closed, pending, current, bus)
}

fn queue_recording_start(
    queue: &RecorderQueue,
    path: PathBuf,
    pending: &Option<PendingSensorConfiguration>,
    state: Option<&configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
) -> Result<(), String> {
    if let Some(request) = pending {
        return Err(format!(
            "camera configuration request {} has not returned",
            request.ticket.request_id
        ));
    }
    let mut start_state = state.cloned();
    if let Some(start_state) = start_state.as_mut() {
        start_state.recording.phase = wire::RecordingPhase::Starting;
        start_state.recording.output_path = Some(
            path.to_str()
                .ok_or_else(|| "recording destination path is not valid UTF-8".to_owned())?
                .to_owned(),
        );
    }
    let snapshot = recording_configuration_snapshot(start_state.as_ref(), capabilities_packet)?;
    queue.push_control(RecorderInput::Start(path, snapshot))
}

fn should_stop_camera_loop(
    shutdown_requested: bool,
    terminal_error: Option<&str>,
    pending: &Option<PendingSensorConfiguration>,
) -> bool {
    (shutdown_requested || terminal_error.is_some()) && pending.is_none()
}

fn recording_freezes_sensor_configuration(
    recording_requested: bool,
    phase: wire::RecordingPhase,
) -> bool {
    recording_requested
        || matches!(
            phase,
            wire::RecordingPhase::Starting
                | wire::RecordingPhase::Recording
                | wire::RecordingPhase::Flushing
                | wire::RecordingPhase::Failed
        )
}

fn has_native_open_time_change(
    before: &configuration::DeviceSensorConfiguration,
    after: &configuration::DeviceSensorConfiguration,
) -> bool {
    before.enable_external_trigger != after.enable_external_trigger
        || before.clock != after.clock
        || before.rate_limiter != after.rate_limiter
}

fn camera_reopen_block_reason(
    pending_sensor_configuration: bool,
    recording_requested: bool,
    pending_recording_control: bool,
    recording_phase: wire::RecordingPhase,
) -> Option<&'static str> {
    if pending_sensor_configuration {
        Some("a camera configuration operation is still pending")
    } else if pending_recording_control
        || recording_freezes_sensor_configuration(recording_requested, recording_phase)
    {
        Some("camera reopen is locked while recording is starting, active, flushing or failed")
    } else {
        None
    }
}

fn reset_acquisition_stats_for_reopen(stats: &Arc<Mutex<StreamStats>>) {
    let mut stats = stats.lock().expect("worker stats poisoned");
    stats.acquisition.sensor_clock_us = 0;
    stats.acquisition.first_sensor_clock_us = None;
    stats.acquisition.session_events = 0;
    stats.acquisition.session_positive_events = 0;
    stats.acquisition.session_negative_events = 0;
    stats.acquisition.total_rate_hz = 0.0;
    stats.acquisition.positive_rate_hz = 0.0;
    stats.acquisition.negative_rate_hz = 0.0;
    stats.acquisition.backlog = 0;
    stats.acquisition.dropped_packets = 0;
    stats.acquisition.dropped_packets_available = false;
    stats.acquisition.driver_status_available = false;
    stats.acquisition.delivery_latency_ms = 0.0;
    stats.recording = RecordingStats::default();
}

fn publish_error(bus: &OutputBus, category: &str, message: &str) {
    let bounded = message.chars().take(512).collect::<String>();
    let _ = bus.publish_critical(error_packet(category, &bounded));
}

fn reopen_camera_with_configuration(
    camera: &mut Option<NativeCamera>,
    sensor: &NativeSensorConfiguration,
) -> Result<NativeCamera, NativeWorkerFailure> {
    let serial = camera
        .as_ref()
        .ok_or_else(|| "camera is already closed for reopen".to_owned())?
        .info()
        .serial
        .clone();
    if serial.is_empty() {
        return Err("camera serial is unavailable; refusing to reopen a different device".into());
    }
    drop(
        camera
            .take()
            .ok_or_else(|| "camera is already closed for reopen".to_owned())?,
    );
    let reopened = open_camera_with_configuration(Some(&serial), Some(sensor))
        .map_err(NativeWorkerFailure::CameraOpen)?;
    if reopened.model() != NativeCameraModel::Evk4 || reopened.info().serial != serial {
        return Err("reopened camera identity does not match the prior EVK4 device".into());
    }
    Ok(reopened)
}

#[derive(Debug)]
enum NativeWorkerFailure {
    CameraOpen(CameraOpenError),
    Categorized {
        category: &'static str,
        message: String,
    },
    Other(String),
}

impl NativeWorkerFailure {
    fn category(&self) -> &'static str {
        match self {
            Self::CameraOpen(error) => error.category(),
            Self::Categorized { category, .. } => category,
            Self::Other(_) => "native_worker",
        }
    }
}

impl std::fmt::Display for NativeWorkerFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CameraOpen(error) => write!(formatter, "could not open camera: {error}"),
            Self::Categorized { message, .. } | Self::Other(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl From<String> for NativeWorkerFailure {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}

impl From<&str> for NativeWorkerFailure {
    fn from(error: &str) -> Self {
        Self::Other(error.to_owned())
    }
}

fn update_visualization_snapshot(
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
    snapshot: &native_rerun::Snapshot,
) {
    let phase = match snapshot.phase {
        native_rerun::Phase::Connecting => wire::VisualizationPhase::Connecting,
        native_rerun::Phase::Disabled => wire::VisualizationPhase::Disabled,
        native_rerun::Phase::Failed => wire::VisualizationPhase::Failed,
    };
    stats.lock().expect("worker stats poisoned").visualization = VisualizationStats {
        phase,
        sampled_events: snapshot.sampled_events,
        skipped_batches: snapshot.skipped_batches,
        queue_bytes: snapshot.queue_bytes,
        error: snapshot.error.clone(),
    };
    bus.publish_diagnostics();
}

struct NativeRerunLifecycle {
    live: bool,
    session: Option<native_rerun::NativeRerun>,
    pending_start: Option<Option<PathBuf>>,
    reported_failure_generation: Option<u64>,
}

impl NativeRerunLifecycle {
    fn new(live: bool) -> Self {
        Self {
            live,
            session: None,
            pending_start: None,
            reported_failure_generation: None,
        }
    }

    fn start(
        &mut self,
        path: Option<PathBuf>,
        dimensions: (u32, u32),
        stats: &Arc<Mutex<StreamStats>>,
        bus: &OutputBus,
    ) {
        match native_rerun::NativeRerun::start(path, self.live, dimensions.0, dimensions.1) {
            Ok(session) => {
                update_visualization_snapshot(stats, bus, &session.snapshot());
                self.session = Some(session);
            }
            Err(error) => {
                let failure = native_rerun::Snapshot {
                    generation: 0,
                    phase: native_rerun::Phase::Failed,
                    sampled_events: 0,
                    skipped_batches: 0,
                    queue_bytes: 0,
                    error: Some(error.clone()),
                    file_path: None,
                    file_finalized: false,
                };
                update_visualization_snapshot(stats, bus, &failure);
                publish_error(bus, "visualization", &error);
            }
        }
    }

    fn poll(&mut self, dimensions: (u32, u32), stats: &Arc<Mutex<StreamStats>>, bus: &OutputBus) {
        if let Some(session) = self.session.as_ref() {
            let snapshot = session.snapshot();
            update_visualization_snapshot(stats, bus, &snapshot);
            if snapshot.phase == native_rerun::Phase::Failed
                && self.reported_failure_generation != Some(snapshot.generation)
            {
                self.reported_failure_generation = Some(snapshot.generation);
                publish_error(
                    bus,
                    "visualization",
                    snapshot
                        .error
                        .as_deref()
                        .unwrap_or("native Rerun session failed"),
                );
            }
            if session.is_finished() {
                let finished = self
                    .session
                    .take()
                    .expect("finished Rerun session")
                    .shutdown();
                update_visualization_snapshot(stats, bus, &finished);
                if finished.phase == native_rerun::Phase::Failed
                    && self.reported_failure_generation != Some(finished.generation)
                {
                    self.reported_failure_generation = Some(finished.generation);
                    publish_error(
                        bus,
                        "visualization",
                        finished
                            .error
                            .as_deref()
                            .unwrap_or("native Rerun session failed"),
                    );
                }
            }
        }
        if self.session.is_none()
            && let Some(path) = self.pending_start.take()
        {
            self.start(path, dimensions, stats, bus);
        }
    }
}

fn handle_rerun_command(
    lifecycle: &mut NativeRerunLifecycle,
    command: WorkerCommand,
    dimensions: (u32, u32),
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
) {
    match command {
        WorkerCommand::EnableRerun(path) => {
            if let Some(session) = lifecycle.session.as_ref() {
                if matches!(
                    session.snapshot().phase,
                    native_rerun::Phase::Disabled | native_rerun::Phase::Failed
                ) {
                    lifecycle.pending_start = Some(path);
                    session.request_shutdown();
                }
            } else {
                lifecycle.pending_start = None;
                lifecycle.start(path, dimensions, stats, bus);
            }
        }
        WorkerCommand::DisableRerun => {
            lifecycle.pending_start = None;
            if let Some(session) = lifecycle.session.as_ref() {
                session.request_shutdown();
                update_visualization_snapshot(stats, bus, &session.snapshot());
            } else {
                stats.lock().expect("worker stats poisoned").visualization =
                    VisualizationStats::default();
                bus.publish_diagnostics();
            }
        }
        _ => unreachable!("only Rerun commands are handled here"),
    }
}

fn reap_native_rerun(
    lifecycle: &mut NativeRerunLifecycle,
    dimensions: (u32, u32),
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
) {
    lifecycle.poll(dimensions, stats, bus);
}

fn route_native_batch(
    batch: &Arc<NativeBatch>,
    session: Option<&native_rerun::NativeRerun>,
    recorder_queue: &RecorderQueue,
    recording_requested: &mut bool,
    bus: &OutputBus,
) {
    if *recording_requested && recorder_queue.push_batch(Arc::clone(batch)).is_err() {
        *recording_requested = false;
        if let Some(error) = recorder_queue.take_unreported_failure() {
            let _ = bus.publish_recording_failure("recording_overflow", &error);
        }
    }
    if let Some(session) = session {
        session.submit(Arc::clone(batch));
    }
}

fn run_camera(
    accumulation_ms: u32,
    bus: Arc<OutputBus>,
    stats: Arc<Mutex<StreamStats>>,
    recorder_queue: Arc<RecorderQueue>,
) -> Result<u64, NativeWorkerFailure> {
    let mut camera = Some(open_camera(None).map_err(NativeWorkerFailure::CameraOpen)?);
    let info = camera.as_ref().expect("opened camera").info().clone();
    if info.width == 0
        || info.height == 0
        || info.width > u16::MAX as u32
        || info.height > u16::MAX as u32
    {
        return Err("camera reported invalid sensor dimensions".into());
    }
    let dimensions = (info.width, info.height);
    let preview_slot = Arc::new(LatestSlot::new());
    {
        let mut status = stats.lock().expect("worker stats poisoned");
        status.preview.accumulation_ms = accumulation_ms;
    }
    let preview_thread = {
        let input = Arc::clone(&preview_slot);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || preview_worker(input, dimensions, accumulation_ms, stats, bus))
    };
    let recorder_thread = {
        let info = info.clone();
        let queue = Arc::clone(&recorder_queue);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || recorder_worker(info, queue, stats, bus))
    };
    bus.publish_critical(ready_packet(&info, 0))?;
    let (mut configuration_state, mut recording_capabilities_packet) =
        match camera.as_ref().expect("opened camera").model() {
            NativeCameraModel::Evk4 => {
                let capabilities = native_configuration::evk4_capabilities()?;
                let packet = device_capabilities_packet(&capabilities)?;
                bus.publish_critical(packet.clone())?;
                let state = native_configuration::initial_configuration_state(
                    camera.as_ref().expect("opened camera"),
                    native_configuration::session_generation(),
                )?;
                publish_configuration_state(&bus, &state)?;
                (Some(state), Some(packet))
            }
            NativeCameraModel::Evk3Hd => {
                let capabilities = native_configuration::evk3_hd_capabilities()?;
                let packet = device_capabilities_packet(&capabilities)?;
                bus.publish_critical(packet.clone())?;
                (None, Some(packet))
            }
        };
    bus.publish_diagnostics();

    let camera_cancel = Arc::new(Mutex::new(
        camera.as_ref().expect("opened camera").cancel_handle(),
    ));
    let cancel_for_reader = Arc::clone(&camera_cancel);
    let (command_sender, command_receiver) = mpsc::sync_channel(16);
    let command_reader = start_control_reader(command_sender, move || {
        if let Ok(cancel) = cancel_for_reader.lock() {
            cancel.wake();
        }
    });
    let mut preview_settings = PreviewSettings {
        accumulation_ms,
        paused: false,
        generation: 0,
    };
    let mut recording_requested = false;
    let mut pending_sensor_configuration: Option<PendingSensorConfiguration> = None;
    let mut terminal_error = None;
    let mut terminal_error_category = None;
    let mut shutdown_requested = false;
    let mut last_diagnostic_clock_us = 0;
    let mut rerun_lifecycle = NativeRerunLifecycle::new(true);

    'camera_loop: loop {
        reap_native_rerun(&mut rerun_lifecycle, dimensions, &stats, &bus);
        if let Err(error) = reconcile_configuration_submission(
            camera.as_mut().expect("active camera"),
            &mut pending_sensor_configuration,
            &mut configuration_state,
            &bus,
        ) {
            terminal_error = Some(format!("could not reconcile camera configuration: {error}"));
        }
        if terminal_error.is_none() && !shutdown_requested {
            loop {
                match command_receiver.try_recv() {
                    Ok(command) => match command {
                        WorkerCommand::StartRecording(path, requested_accumulation) => {
                            match queue_recording_start(
                                &recorder_queue,
                                path,
                                &pending_sensor_configuration,
                                configuration_state.as_ref(),
                                recording_capabilities_packet.as_deref(),
                            ) {
                                Ok(()) => {
                                    if requested_accumulation > 0
                                        && requested_accumulation
                                            != preview_settings.accumulation_ms
                                    {
                                        preview_settings.accumulation_ms = requested_accumulation;
                                        preview_settings.generation =
                                            preview_settings.generation.saturating_add(1);
                                        update_preview_slot(
                                            &preview_slot,
                                            &stats,
                                            &bus,
                                            &preview_settings,
                                            None,
                                        );
                                    }
                                    recording_requested = true;
                                }
                                Err(error) => publish_error(&bus, "recording_start", &error),
                            }
                        }
                        WorkerCommand::StopRecording => {
                            match recorder_queue.push_control(RecorderInput::Stop) {
                                Ok(()) => recording_requested = false,
                                Err(error) => publish_error(&bus, "recording_stop", &error),
                            }
                        }
                        WorkerCommand::PausePreview => {
                            preview_settings.paused = true;
                            preview_settings.generation =
                                preview_settings.generation.saturating_add(1);
                            update_preview_slot(
                                &preview_slot,
                                &stats,
                                &bus,
                                &preview_settings,
                                None,
                            );
                        }
                        WorkerCommand::ResumePreview => {
                            preview_settings.paused = false;
                            preview_settings.generation =
                                preview_settings.generation.saturating_add(1);
                            update_preview_slot(
                                &preview_slot,
                                &stats,
                                &bus,
                                &preview_settings,
                                None,
                            );
                        }
                        command @ (WorkerCommand::EnableRerun(_) | WorkerCommand::DisableRerun) => {
                            handle_rerun_command(
                                &mut rerun_lifecycle,
                                command,
                                dimensions,
                                &stats,
                                &bus,
                            );
                        }
                        WorkerCommand::Configure(request) => {
                            let Some(previous) = configuration_state.clone() else {
                                publish_error(
                                    &bus,
                                    "configuration_unavailable",
                                    "native camera controls are unavailable for this model",
                                );
                                continue;
                            };
                            if request.session_generation != previous.session_generation {
                                publish_error(
                                    &bus,
                                    "configuration_stale",
                                    "configuration session generation is stale",
                                );
                                continue;
                            }
                            if request.request_id <= previous.request_id {
                                publish_error(
                                    &bus,
                                    "configuration_stale",
                                    "configuration request ID is stale or duplicated",
                                );
                                continue;
                            }
                            let sensor_changed = request.requested != previous.requested;
                            let reject_reason = if pending_sensor_configuration.is_some() {
                                Some(
                                    "a previous camera configuration call is still pending"
                                        .to_owned(),
                                )
                            } else if request.transport != previous.transport {
                                Some("native transport changes require an explicit reopen and are not applied live".to_owned())
                            } else if sensor_changed {
                                let phase =
                                    stats.lock().expect("worker stats poisoned").recording.phase;
                                if recording_freezes_sensor_configuration(
                                    recording_requested,
                                    phase,
                                ) || recording_freezes_sensor_configuration(
                                    false,
                                    request.recording.phase,
                                ) {
                                    Some("trial-sensitive camera controls are locked while recording is starting, active, flushing or failed".to_owned())
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            if let Some(error) = reject_reason {
                                let rejected =
                                    native_configuration::rejected_state(request, &previous, error);
                                publish_configuration_state(&bus, &rejected)?;
                                configuration_state = Some(rejected);
                                continue;
                            }
                            if !sensor_changed {
                                let unchanged = native_configuration::unchanged_sensor_state(
                                    request, &previous,
                                );
                                publish_configuration_state(&bus, &unchanged)?;
                                configuration_state = Some(unchanged);
                                continue;
                            }
                            let sensor = match native_configuration::native_sensor_configuration(
                                &request.requested,
                            ) {
                                Ok(sensor) => sensor,
                                Err(error) => {
                                    let rejected = native_configuration::rejected_state(
                                        request, &previous, error,
                                    );
                                    publish_configuration_state(&bus, &rejected)?;
                                    configuration_state = Some(rejected);
                                    continue;
                                }
                            };
                            if has_native_open_time_change(&previous.requested, &request.requested)
                            {
                                let capabilities = match native_configuration::evk4_capabilities() {
                                    Ok(capabilities) => capabilities,
                                    Err(error) => {
                                        let rejected = native_configuration::rejected_state(
                                            request, &previous, error,
                                        );
                                        publish_configuration_state(&bus, &rejected)?;
                                        configuration_state = Some(rejected);
                                        continue;
                                    }
                                };
                                let reopen_changes =
                                    configuration::validate_reopen_sensor_configuration(
                                        &previous.requested,
                                        &request.requested,
                                        &capabilities,
                                    );
                                match reopen_changes {
                                    Ok(true) => {}
                                    Ok(false) => {
                                        let rejected = native_configuration::rejected_state(
                                            request,
                                            &previous,
                                            "reopen request did not change an open-time field"
                                                .into(),
                                        );
                                        publish_configuration_state(&bus, &rejected)?;
                                        configuration_state = Some(rejected);
                                        continue;
                                    }
                                    Err(error) => {
                                        let rejected = native_configuration::rejected_state(
                                            request,
                                            &previous,
                                            format!("invalid reopen configuration: {error:?}"),
                                        );
                                        publish_configuration_state(&bus, &rejected)?;
                                        configuration_state = Some(rejected);
                                        continue;
                                    }
                                }
                                let recording_phase =
                                    stats.lock().expect("worker stats poisoned").recording.phase;
                                if let Some(error) = camera_reopen_block_reason(
                                    pending_sensor_configuration.is_some(),
                                    recording_requested,
                                    recorder_queue.has_pending_control_operations(),
                                    recording_phase,
                                ) {
                                    let rejected = native_configuration::rejected_state(
                                        request,
                                        &previous,
                                        error.into(),
                                    );
                                    publish_configuration_state(&bus, &rejected)?;
                                    configuration_state = Some(rejected);
                                    continue;
                                }
                                let generation = match native_configuration::next_session_generation(
                                    previous.session_generation,
                                ) {
                                    Ok(generation) => generation,
                                    Err(error) => {
                                        let failed = native_configuration::failed_state(
                                            request,
                                            &previous,
                                            error.clone(),
                                        );
                                        publish_configuration_state(&bus, &failed)?;
                                        configuration_state = Some(failed);
                                        terminal_error = Some(error);
                                        break 'camera_loop;
                                    }
                                };
                                let pending =
                                    native_configuration::pending_state(request.clone(), &previous);
                                publish_configuration_state(&bus, &pending)?;
                                configuration_state = Some(pending);
                                preview_settings.generation =
                                    preview_settings.generation.saturating_add(1);
                                update_preview_slot(
                                    &preview_slot,
                                    &stats,
                                    &bus,
                                    &preview_settings,
                                    None,
                                );
                                reset_acquisition_stats_for_reopen(&stats);
                                last_diagnostic_clock_us = 0;
                                bus.publish_diagnostics();
                                let reopened =
                                    match reopen_camera_with_configuration(&mut camera, &sensor) {
                                        Ok(camera) => camera,
                                        Err(error) => {
                                            terminal_error_category = Some(error.category());
                                            let message = format!("camera reopen failed: {error}");
                                            let failed = native_configuration::failed_state(
                                                request,
                                                &previous,
                                                message.clone(),
                                            );
                                            publish_configuration_state(&bus, &failed)?;
                                            configuration_state = Some(failed);
                                            publish_error(
                                                &bus,
                                                terminal_error_category.unwrap_or("camera_reopen"),
                                                &message,
                                            );
                                            terminal_error = Some(message);
                                            break 'camera_loop;
                                        }
                                    };
                                camera = Some(reopened);
                                let reopened_cancel =
                                    camera.as_ref().expect("reopened camera").cancel_handle();
                                *camera_cancel.lock().expect("camera cancel handle poisoned") =
                                    reopened_cancel.clone();
                                reopened_cancel.wake();
                                let reopened_state =
                                    match native_configuration::reopened_configuration_state(
                                        camera.as_ref().expect("reopened camera"),
                                        &previous,
                                        generation,
                                    ) {
                                        Ok(state) => state,
                                        Err(error) => {
                                            let message = format!(
                                                "could not establish reopened camera state: {error}"
                                            );
                                            let failed = native_configuration::failed_state(
                                                request,
                                                &previous,
                                                message.clone(),
                                            );
                                            publish_configuration_state(&bus, &failed)?;
                                            configuration_state = Some(failed);
                                            terminal_error = Some(message);
                                            break 'camera_loop;
                                        }
                                    };
                                let reopened_info =
                                    camera.as_ref().expect("reopened camera").info().clone();
                                let reopened_capabilities =
                                    native_configuration::evk4_capabilities()?;
                                let reopened_capabilities_packet =
                                    device_capabilities_packet(&reopened_capabilities)?;
                                bus.publish_critical(ready_packet(&reopened_info, 0))?;
                                bus.publish_critical(reopened_capabilities_packet.clone())?;
                                publish_configuration_state(&bus, &reopened_state)?;
                                recording_capabilities_packet = Some(reopened_capabilities_packet);
                                configuration_state = Some(reopened_state);
                                bus.publish_diagnostics();
                                continue 'camera_loop;
                            }
                            let ticket = NativeConfigurationTicket {
                                session_generation: request.session_generation,
                                request_id: request.request_id,
                            };
                            let pending = native_configuration::pending_state(request, &previous);
                            pending_sensor_configuration = Some(PendingSensorConfiguration {
                                ticket,
                                requested: pending.clone(),
                                previous,
                            });
                            configuration_state = Some(pending);
                            match camera
                                .as_mut()
                                .expect("active camera")
                                .submit_sensor_configuration(ticket, &sensor)
                            {
                                Ok(()) => {}
                                Err(error) => {
                                    let pending_request =
                                        pending_sensor_configuration.take().expect(
                                            "registered configuration request before submission",
                                        );
                                    let rejected = native_configuration::rejected_state(
                                        pending_request.requested,
                                        &pending_request.previous,
                                        error,
                                    );
                                    publish_configuration_state(&bus, &rejected)?;
                                    configuration_state = Some(rejected);
                                }
                            }
                        }
                        WorkerCommand::Shutdown => {
                            shutdown_requested = true;
                            break;
                        }
                        WorkerCommand::Unsupported(message) => {
                            publish_error(&bus, "unsupported_control", &message);
                        }
                        WorkerCommand::Fatal(message) => {
                            terminal_error = Some(message);
                            break;
                        }
                    },
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        shutdown_requested = true;
                        break;
                    }
                }
            }
        }
        if let Err(error) = reconcile_configuration_submission(
            camera.as_mut().expect("active camera"),
            &mut pending_sensor_configuration,
            &mut configuration_state,
            &bus,
        ) {
            terminal_error = Some(format!("could not reconcile camera configuration: {error}"));
        }
        if should_stop_camera_loop(
            shutdown_requested,
            terminal_error.as_deref(),
            &pending_sensor_configuration,
        ) {
            break;
        }
        if INTERRUPTED.swap(false, Ordering::Relaxed) {
            shutdown_requested = true;
            if should_stop_camera_loop(
                shutdown_requested,
                terminal_error.as_deref(),
                &pending_sensor_configuration,
            ) {
                break;
            }
        }
        reap_native_rerun(&mut rerun_lifecycle, dimensions, &stats, &bus);
        match camera.as_mut().expect("active camera").next_batch() {
            Ok(Some(batch)) => {
                if batch.events.len() > MAX_NATIVE_BATCH_EVENTS {
                    terminal_error = Some(format!(
                        "camera batch exceeded the {}-event contract",
                        MAX_NATIVE_BATCH_EVENTS
                    ));
                    continue;
                }
                let clock_regression = {
                    let mut status = stats.lock().expect("worker stats poisoned");
                    if status.acquisition.first_sensor_clock_us.is_some()
                        && batch.sensor_clock_us < status.acquisition.sensor_clock_us
                    {
                        Some(status.acquisition.sensor_clock_us)
                    } else {
                        record_batch_stats(&mut status, &batch);
                        None
                    }
                };
                if let Some(previous) = clock_regression {
                    terminal_error = Some(format!(
                        "sensor clock regressed from {previous} to {} microseconds",
                        batch.sensor_clock_us
                    ));
                    continue;
                }
                if !preview_settings.paused {
                    update_preview_slot(
                        &preview_slot,
                        &stats,
                        &bus,
                        &preview_settings,
                        Some(Arc::clone(&batch)),
                    );
                }
                route_native_batch(
                    &batch,
                    rerun_lifecycle.session.as_ref(),
                    &recorder_queue,
                    &mut recording_requested,
                    &bus,
                );
                if batch
                    .sensor_clock_us
                    .saturating_sub(last_diagnostic_clock_us)
                    >= 100_000
                {
                    last_diagnostic_clock_us = batch.sensor_clock_us;
                    bus.publish_diagnostics();
                }
            }
            Ok(None) => {
                if camera.as_ref().expect("active camera").is_closed() {
                    if let Err(error) = reconcile_configuration_submission(
                        camera.as_mut().expect("active camera"),
                        &mut pending_sensor_configuration,
                        &mut configuration_state,
                        &bus,
                    ) {
                        terminal_error = Some(format!(
                            "could not reconcile camera configuration after close: {error}"
                        ));
                    }
                    if pending_sensor_configuration.is_none() {
                        break;
                    }
                }
            }
            Err(error) => {
                let camera_error = format!("camera read failed: {error}");
                terminal_error_category = Some("camera_read");
                terminal_error = Some(camera_error.clone());
                if let Err(reconciliation_error) = reconcile_configuration_submission(
                    camera.as_mut().expect("active camera"),
                    &mut pending_sensor_configuration,
                    &mut configuration_state,
                    &bus,
                ) {
                    terminal_error = Some(format!(
                        "{camera_error}; configuration reconciliation failed: {reconciliation_error}"
                    ));
                }
                if pending_sensor_configuration.is_none() {
                    break;
                }
            }
        }
    }

    let rerun_cleanup = rerun_lifecycle.session.take().map(|session| {
        session.request_shutdown();
        let stopping = session.snapshot();
        let worker = thread::spawn(move || session.shutdown());
        (stopping, worker)
    });
    preview_slot.close();
    let final_recording_command = match terminal_error.as_ref() {
        Some(error) => RecorderInput::Abort(error.clone()),
        None => RecorderInput::Shutdown,
    };
    let _ = recorder_queue.push_control(final_recording_command);
    recorder_queue.close();
    drop(command_reader);
    let _ = preview_thread.join();
    let _ = recorder_thread.join();
    if let Some((mut stopping, worker)) = rerun_cleanup {
        let deadline = Instant::now() + RERUN_SHUTDOWN_TIMEOUT;
        while !worker.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if worker.is_finished() {
            let finished = worker.join().unwrap_or(stopping);
            update_visualization_snapshot(&stats, &bus, &finished);
        } else {
            stopping.phase = native_rerun::Phase::Failed;
            stopping.error = Some("native Rerun shutdown exceeded its bounded cleanup time".into());
            update_visualization_snapshot(&stats, &bus, &stopping);
            publish_error(
                &bus,
                "visualization",
                stopping
                    .error
                    .as_deref()
                    .unwrap_or("native Rerun shutdown timed out"),
            );
        }
    }
    let total_events = stats
        .lock()
        .expect("worker stats poisoned")
        .acquisition
        .total_events;
    match terminal_error {
        Some(message) => Err(match terminal_error_category {
            Some(category) => NativeWorkerFailure::Categorized { category, message },
            None => NativeWorkerFailure::Other(message),
        }),
        None => Ok(total_events),
    }
}

fn parse_arguments() -> Result<u32, String> {
    let mut arguments = env::args().skip(1);
    let mode = arguments
        .next()
        .ok_or_else(|| "usage: capture_native camera [--accumulation-ms N]".to_owned())?;
    if mode != "camera" {
        return Err(format!("unsupported native worker mode: {mode}"));
    }
    let mut accumulation_ms = 50;
    while let Some(argument) = arguments.next() {
        if argument == "--accumulation-ms" {
            let value = arguments
                .next()
                .ok_or_else(|| "--accumulation-ms requires a value".to_owned())?;
            accumulation_ms = value
                .parse()
                .map_err(|_| "--accumulation-ms must be an unsigned integer".to_owned())?;
        } else {
            return Err(format!("unsupported native worker argument: {argument}"));
        }
    }
    Ok(accumulation_ms)
}

fn main() -> ExitCode {
    install_interrupt_handler();
    let started = Instant::now();
    let bus = Arc::new(OutputBus::default());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let recorder_queue = Arc::new(RecorderQueue::new());
    let writer = output_writer(
        Arc::clone(&bus),
        Arc::clone(&stats),
        Arc::clone(&recorder_queue),
    );
    let result = match parse_arguments() {
        Ok(accumulation_ms) => run_camera(
            accumulation_ms,
            Arc::clone(&bus),
            Arc::clone(&stats),
            Arc::clone(&recorder_queue),
        ),
        Err(error) => Err(error.into()),
    };
    let total_events = stats
        .lock()
        .expect("worker stats poisoned")
        .acquisition
        .total_events;
    let terminal_error = result.as_ref().err().map(ToString::to_string);
    let terminal_category = result
        .as_ref()
        .err()
        .map_or("native_worker", NativeWorkerFailure::category);
    if let Some(error) = terminal_error.as_deref() {
        publish_error(&bus, terminal_category, error);
        eprintln!("{error}");
    }
    let final_diagnostics = diagnostics_packet(
        &stats.lock().expect("worker stats poisoned"),
        recorder_queue.pending_bytes(),
    );
    let _ = bus.publish_critical(final_diagnostics);
    let terminal = finished_packet(
        total_events,
        started.elapsed().as_secs_f64(),
        terminal_error.as_deref(),
    );
    let _ = bus.publish_terminal(terminal);
    bus.close();
    let writer_result = writer
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("native worker output thread panicked")));
    if let Err(error) = writer_result {
        eprintln!("native worker output failed: {error}");
        return ExitCode::FAILURE;
    }
    if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unavailable_recording_start(path: PathBuf) -> RecorderInput {
        RecorderInput::Start(
            path,
            recording_configuration_snapshot(None, None)
                .expect("explicit unavailable recording snapshot"),
        )
    }

    struct ScratchDirectory(PathBuf);

    impl ScratchDirectory {
        fn new() -> Self {
            let root = PathBuf::from(env::var_os("TMPDIR").expect("scratch TMPDIR"));
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after Unix epoch")
                .as_nanos();
            let path = root.join(format!(
                "capture-native-recorder-overflow-{}-{unique}",
                std::process::id()
            ));
            std::fs::create_dir(&path).expect("create isolated recorder test directory");
            Self(path)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for ScratchDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn oversized_for_queue_batch(sensor_clock_us: u64) -> Arc<NativeBatch> {
        Arc::new(NativeBatch {
            events: vec![
                native_stream_types::NativeEvent {
                    t_us: sensor_clock_us,
                    x: 1,
                    y: 1,
                    on: true,
                };
                MAX_NATIVE_BATCH_EVENTS
            ],
            triggers: Vec::new(),
            sensor_clock_us,
            received_at: Instant::now(),
            health: None,
        })
    }

    fn packet_envelope(packet: &[u8]) -> wire::Envelope<'_> {
        wire::size_prefixed_root_as_envelope_with_opts(&VerifierOptions::default(), packet)
            .expect("valid size-prefixed packet")
    }

    #[test]
    fn native_diagnostics_keep_unavailable_drop_count_separate_from_measured_zero() {
        for (dropped_packets, expected_available) in
            [(None, false), (Some(0), true), (Some(9), true)]
        {
            let mut stats = StreamStats::default();
            let batch = NativeBatch {
                events: Vec::new(),
                triggers: Vec::new(),
                sensor_clock_us: 10,
                received_at: Instant::now(),
                health: Some(native_stream_types::NativeDriverHealth {
                    backlog_packets: 7,
                    dropped_packets,
                    delivery_latency_ms: 13.5,
                }),
            };
            record_batch_stats(&mut stats, &batch);
            let packet = diagnostics_packet(&stats, 0);
            let diagnostics = packet_envelope(&packet)
                .payload_as_diagnostics()
                .expect("diagnostics payload");
            let acquisition = diagnostics.acquisition().expect("acquisition diagnostics");

            assert!(acquisition.driver_status_available());
            assert_eq!(acquisition.backlog(), 7);
            assert_eq!(acquisition.dropped_packets_available(), expected_available);
            assert_eq!(acquisition.dropped_packets(), dropped_packets.unwrap_or(0));
            assert_eq!(acquisition.delivery_latency_ms(), 13.5);
        }
    }

    #[test]
    fn reopen_reset_keeps_capture_totals_and_resets_session_clock_health() {
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        {
            let mut snapshot = stats.lock().unwrap();
            snapshot.acquisition.total_events = 19;
            snapshot.acquisition.session_events = 19;
            snapshot.acquisition.first_sensor_clock_us = Some(100);
            snapshot.acquisition.sensor_clock_us = 200;
            snapshot.acquisition.backlog = 4;
            snapshot.acquisition.driver_status_available = true;
        }

        reset_acquisition_stats_for_reopen(&stats);

        let snapshot = stats.lock().unwrap();
        assert_eq!(snapshot.acquisition.total_events, 19);
        assert_eq!(snapshot.acquisition.session_events, 0);
        assert_eq!(snapshot.acquisition.first_sensor_clock_us, None);
        assert_eq!(snapshot.acquisition.sensor_clock_us, 0);
        assert!(!snapshot.acquisition.driver_status_available);
        assert_eq!(snapshot.recording.phase, wire::RecordingPhase::Idle);
    }

    fn configuration_state_fixture() -> configuration::ConfigurationState {
        let sensor = configuration::DeviceSensorConfiguration::default();
        configuration::ConfigurationState {
            session_generation: 73,
            request_id: 1,
            requested: sensor.clone(),
            current: Some(sensor.clone()),
            current_origin: wire::ValueOrigin::ApplicationShadow,
            applied: Some(sensor),
            applied_origin: wire::ValueOrigin::ApplicationShadow,
            apply_status: wire::ApplyStatus::AppliedUnverified,
            readback_mode: wire::ReadbackMode::Unavailable,
            acknowledged_request_id: 1,
            transport: native_configuration::native_transport_options(),
            visualization: configuration::VisualizationSettings::default(),
            recording: configuration::RecordingState {
                phase: wire::RecordingPhase::Idle,
                output_path: None,
                session_generation: 73,
                sensor_configuration_policy: wire::SensorConfigurationPolicy::FreezeDuringRecording,
            },
            error: None,
        }
    }

    fn pending_configuration_fixture() -> PendingSensorConfiguration {
        let previous = configuration_state_fixture();
        let mut requested = previous.clone();
        requested.request_id = 2;
        requested.requested.biases.fo = 84;
        let requested = native_configuration::pending_state(requested, &previous);
        PendingSensorConfiguration {
            ticket: NativeConfigurationTicket {
                session_generation: 73,
                request_id: 2,
            },
            requested,
            previous,
        }
    }

    fn next_packet(bus: &OutputBus) -> Vec<u8> {
        match bus.wait_next() {
            Some(OutputItem::Packet(packet)) => packet,
            Some(OutputItem::Diagnostics) => panic!("configuration emitted diagnostics first"),
            None => panic!("expected a published worker packet"),
        }
    }

    #[test]
    fn invalid_preview_settings_publish_error_close_slot_and_skip_acknowledgement() {
        let input = Arc::new(LatestSlot::new());
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        stats.lock().unwrap().preview.accumulation_ms = 10;
        let bus = Arc::new(OutputBus::default());
        let worker = {
            let input = Arc::clone(&input);
            let stats = Arc::clone(&stats);
            let bus = Arc::clone(&bus);
            thread::spawn(move || preview_worker(input, (1, 1), 10, stats, bus))
        };

        assert!(
            input
                .publish(PreviewInput {
                    batch: None,
                    settings: PreviewSettings {
                        accumulation_ms: 0,
                        paused: true,
                        generation: 1,
                    },
                })
                .is_ok()
        );
        let output = bus.wait_next().expect("preview settings error packet");
        let input_closed_on_error = input.counters().closed;
        input.close();
        worker
            .join()
            .expect("preview worker exits after settings error");
        assert!(input_closed_on_error);

        let OutputItem::Packet(packet) = output else {
            panic!("invalid preview settings were acknowledged");
        };
        let error = packet_envelope(&packet)
            .payload_as_session_error()
            .expect("preview settings error payload");
        assert_eq!(error.category(), Some("preview_settings"));
        let stats = stats.lock().unwrap();
        assert_eq!(stats.preview.accumulation_ms, 10);
        assert!(!stats.preview.paused);
    }

    #[test]
    fn returned_configuration_submission_publishes_unverified_terminal_state() {
        let owner = pending_configuration_fixture();
        let previous = owner.previous.clone();
        let ticket = owner.ticket;
        let mut pending = Some(owner);
        let mut current = Some(previous.clone());
        let bus = OutputBus::default();

        reconcile_configuration_submission_result(
            Ok(Some(NativeConfigurationSubmission {
                ticket,
                status: NativeConfigurationCallStatus::DriverCallReturned,
            })),
            false,
            &mut pending,
            &mut current,
            &bus,
        )
        .unwrap();

        assert!(pending.is_none());
        let current = current.unwrap();
        assert_eq!(current.request_id, ticket.request_id);
        assert_eq!(current.apply_status, wire::ApplyStatus::DriverCallReturned);
        assert_eq!(
            current.acknowledged_request_id,
            previous.acknowledged_request_id
        );
        assert_eq!(current.current, previous.current);
        assert_eq!(current.current_origin, previous.current_origin);
        assert_eq!(current.applied, previous.applied);
        assert_eq!(current.applied_origin, previous.applied_origin);
        assert_eq!(current.readback_mode, wire::ReadbackMode::Unavailable);
        assert_ne!(current.requested, previous.requested);

        let packet = next_packet(&bus);
        let decoded =
            configuration::decode_configuration_state(&packet, Some(73), Some(1), None).unwrap();
        assert_eq!(decoded, current);
        assert_eq!(
            packet_envelope(&packet).payload_type(),
            wire::Payload::ConfigurationState
        );
    }

    #[test]
    fn older_terminal_configuration_completion_does_not_replace_newer_request_state() {
        let owner = pending_configuration_fixture();
        let ticket = owner.ticket;
        let previous = owner.previous.clone();
        let mut newer_request = previous.clone();
        newer_request.request_id = ticket.request_id + 1;
        newer_request.requested.biases.fo = 96;
        let newer = native_configuration::rejected_state(
            newer_request,
            &previous,
            "newer request was rejected while the driver call was pending".into(),
        );
        let mut pending = Some(owner);
        let mut current = Some(newer.clone());
        let bus = OutputBus::default();

        reconcile_configuration_submission_result(
            Ok(Some(NativeConfigurationSubmission {
                ticket,
                status: NativeConfigurationCallStatus::DriverCallReturned,
            })),
            false,
            &mut pending,
            &mut current,
            &bus,
        )
        .unwrap();

        assert!(pending.is_none());
        assert_eq!(current.unwrap(), newer);
        let response =
            configuration::decode_configuration_state(&next_packet(&bus), Some(73), Some(1), None)
                .unwrap();
        assert_eq!(response.request_id, ticket.request_id);
        assert_eq!(response.apply_status, wire::ApplyStatus::DriverCallReturned);
        assert_eq!(
            response.acknowledged_request_id,
            previous.acknowledged_request_id
        );
    }

    #[test]
    fn stale_and_duplicate_configuration_completions_never_replace_the_current_owner() {
        let owner = pending_configuration_fixture();
        let ticket = owner.ticket;
        let previous = owner.previous.clone();
        let mut pending = Some(owner);
        let mut current = Some(previous.clone());
        let bus = OutputBus::default();
        let stale = NativeConfigurationSubmission {
            ticket: NativeConfigurationTicket {
                session_generation: 72,
                request_id: ticket.request_id,
            },
            status: NativeConfigurationCallStatus::DriverCallReturned,
        };

        reconcile_configuration_submission_result(
            Ok(Some(stale)),
            false,
            &mut pending,
            &mut current,
            &bus,
        )
        .unwrap();
        assert_eq!(pending.as_ref().unwrap().ticket, ticket);
        assert_eq!(current.as_ref().unwrap(), &previous);
        let stale_error = next_packet(&bus);
        assert_eq!(
            packet_envelope(&stale_error).payload_type(),
            wire::Payload::SessionError
        );

        let matching = NativeConfigurationSubmission {
            ticket,
            status: NativeConfigurationCallStatus::DriverCallReturned,
        };
        reconcile_configuration_submission_result(
            Ok(Some(matching)),
            false,
            &mut pending,
            &mut current,
            &bus,
        )
        .unwrap();
        assert!(pending.is_none());
        let completed = current.clone().unwrap();
        let _ = next_packet(&bus);

        reconcile_configuration_submission_result(
            Ok(Some(matching)),
            false,
            &mut pending,
            &mut current,
            &bus,
        )
        .unwrap();
        assert!(pending.is_none());
        assert_eq!(current.unwrap(), completed);
        let duplicate_error = next_packet(&bus);
        let duplicate_envelope = packet_envelope(&duplicate_error);
        assert_eq!(
            duplicate_envelope.payload_type(),
            wire::Payload::SessionError
        );
        assert_eq!(
            duplicate_envelope
                .payload_as_session_error()
                .unwrap()
                .category(),
            Some("configuration_orphan_completion")
        );
    }

    #[test]
    fn camera_close_fails_only_the_matching_pending_request_and_keeps_acknowledged_shadow() {
        let owner = pending_configuration_fixture();
        let previous = owner.previous.clone();
        let mut pending = Some(owner);
        let mut current = Some(previous.clone());
        let bus = OutputBus::default();

        reconcile_configuration_submission_result(
            Err("camera configuration submission notifications are closed".into()),
            true,
            &mut pending,
            &mut current,
            &bus,
        )
        .unwrap();

        assert!(pending.is_none());
        let failed = current.unwrap();
        assert_eq!(failed.apply_status, wire::ApplyStatus::Failed);
        assert_eq!(
            failed.acknowledged_request_id,
            previous.acknowledged_request_id
        );
        assert_eq!(failed.current, previous.current);
        assert_eq!(failed.applied, previous.applied);
        assert!(
            failed
                .error
                .as_deref()
                .is_some_and(|error| error.contains("closed"))
        );
        let packet = next_packet(&bus);
        let decoded =
            configuration::decode_configuration_state(&packet, Some(73), Some(1), None).unwrap();
        assert_eq!(decoded, failed);
    }

    #[test]
    fn pending_configuration_blocks_record_start_and_delays_shutdown_exit() {
        let owner = pending_configuration_fixture();
        let queue = RecorderQueue::new();
        let path = PathBuf::from("synthetic-labeled-fixture.mcap");
        assert!(queue_recording_start(&queue, path.clone(), &Some(owner), None, None).is_err());
        assert!(queue.state.lock().unwrap().items.is_empty());

        assert!(!should_stop_camera_loop(
            true,
            None,
            &Some(pending_configuration_fixture())
        ));
        assert!(!should_stop_camera_loop(
            false,
            Some("worker is stopping"),
            &Some(pending_configuration_fixture())
        ));
        assert!(should_stop_camera_loop(true, None, &None));
        assert!(queue_recording_start(&queue, path.clone(), &None, None, None).is_ok());
        match queue.wait_pop() {
            Some(RecorderItem::Input(RecorderInput::Start(queued_path, configuration))) => {
                assert_eq!(queued_path, path);
                let metadata: BTreeMap<_, _> = configuration.metadata.into_iter().collect();
                assert_eq!(metadata["configuration_state_status"], "unavailable");
                assert_eq!(
                    metadata["configuration_state_missing_reason"],
                    "not_available_at_recording_start"
                );
                assert_eq!(metadata["device_capabilities_status"], "unavailable");
                assert_eq!(configuration.attachments.len(), 0);
            }
            _ => panic!("recording start was not queued after configuration release"),
        }
    }

    #[test]
    fn recording_start_queues_starting_snapshot_and_keeps_live_state_on_rejection() {
        let path = PathBuf::from("requested/output/recording.mcap");
        let state = configuration_state_fixture();
        let original = state.clone();
        let capabilities =
            configuration::evk4_device_capabilities("0.18.2", None).expect("build EVK4 snapshot");
        let capabilities_packet =
            device_capabilities_packet(&capabilities).expect("encode EVK4 capabilities snapshot");
        let accepted = RecorderQueue::new();

        queue_recording_start(
            &accepted,
            path.clone(),
            &None,
            Some(&state),
            Some(&capabilities_packet),
        )
        .expect("recording start admitted");
        assert_eq!(state, original);

        let queued_configuration = match accepted.wait_pop() {
            Some(RecorderItem::Input(RecorderInput::Start(queued_path, configuration))) => {
                assert_eq!(queued_path, path);
                configuration
            }
            _ => panic!("recording start was not admitted to the production recorder queue"),
        };
        let metadata: BTreeMap<_, _> = queued_configuration.metadata.iter().cloned().collect();
        assert_eq!(metadata["configuration_recording_phase"], "STARTING");
        assert_eq!(metadata["configuration_session_generation"], "73");
        assert_eq!(metadata["configuration_request_id"], "1");
        assert_eq!(metadata["configuration_acknowledged_request_id"], "1");
        assert_eq!(
            metadata["configuration_acknowledged_application_status"],
            "available"
        );
        assert_eq!(
            metadata["configuration_current_origin"],
            "APPLICATION_SHADOW"
        );
        assert_eq!(
            metadata["configuration_applied_origin"],
            "APPLICATION_SHADOW"
        );
        assert_eq!(metadata["configuration_readback_mode"], "UNAVAILABLE");
        assert_eq!(metadata["device_capabilities_status"], "available");
        assert_eq!(
            metadata["device_capabilities_sha256"],
            sha256_hex(&capabilities_packet)
        );
        assert_eq!(
            metadata["device_capabilities_missing_reason"],
            "not_applicable"
        );
        assert_eq!(queued_configuration.attachments.len(), 2);
        assert!(
            recorder_start_retained_bytes(&path, &queued_configuration)
                <= RECORDER_START_CONFIGURATION_BYTES_LIMIT
        );

        let packet = queued_configuration
            .attachments
            .iter()
            .find(|(name, _, _)| name == "configuration-state.pcapmsg")
            .map(|(_, _, packet)| packet)
            .expect("queued configuration-state attachment");
        assert_eq!(
            configuration::decode_configuration_state(
                packet,
                Some(state.session_generation),
                Some(state.request_id),
                None,
            ),
            Err(configuration::ConfigurationError::InvalidRequestId)
        );
        let decoded = configuration::decode_configuration_state(
            packet,
            Some(state.session_generation),
            None,
            None,
        )
        .expect("decode queued recording-start snapshot");
        let mut expected = state.clone();
        expected.recording.phase = wire::RecordingPhase::Starting;
        expected.recording.output_path = Some(path.to_str().unwrap().to_owned());
        assert_eq!(decoded, expected);

        let capability_packet = queued_configuration
            .attachments
            .iter()
            .find(|(name, _, _)| name == "device-capabilities.pcapmsg")
            .map(|(_, _, packet)| packet)
            .expect("queued device-capabilities attachment");
        assert_eq!(
            configuration::decode_device_capabilities(capability_packet)
                .expect("decode queued device-capabilities snapshot"),
            capabilities
        );
        assert_eq!(state, original);

        let rejected = RecorderQueue::new();
        for _ in 0..RECORDER_QUEUE_CONTROL_LIMIT {
            rejected
                .push_control(RecorderInput::Stop)
                .expect("fill bounded recorder control queue");
        }
        let error = queue_recording_start(
            &rejected,
            path.clone(),
            &None,
            Some(&state),
            Some(&capabilities_packet),
        )
        .expect_err("full recorder queue rejects start admission");
        assert!(error.contains("queue is full"));
        assert_eq!(state, original);
        let rejected_queue = rejected.state.lock().unwrap();
        assert_eq!(rejected_queue.items.len(), RECORDER_QUEUE_CONTROL_LIMIT);
        assert!(
            rejected_queue
                .items
                .iter()
                .all(|item| matches!(item, RecorderInput::Stop))
        );
    }

    #[test]
    fn reopen_admission_blocks_active_recording_and_pending_recorder_controls() {
        assert!(
            camera_reopen_block_reason(false, true, false, wire::RecordingPhase::Idle).is_some()
        );
        assert!(
            camera_reopen_block_reason(false, false, false, wire::RecordingPhase::Recording)
                .is_some()
        );
        assert!(
            camera_reopen_block_reason(false, false, true, wire::RecordingPhase::Idle).is_some()
        );
        assert!(
            camera_reopen_block_reason(true, false, false, wire::RecordingPhase::Idle).is_some()
        );
        assert_eq!(
            camera_reopen_block_reason(false, false, false, wire::RecordingPhase::Idle),
            None
        );
    }

    #[test]
    fn ready_and_terminal_packets_use_the_production_v1_envelope() {
        let info = NativeDeviceInfo {
            name: "EVK fixture descriptor".into(),
            serial: "fixture-serial".into(),
            width: 640,
            height: 480,
        };
        let ready = ready_packet(&info, 17);
        let envelope = packet_envelope(&ready);
        assert_eq!(envelope.version(), 1);
        assert_eq!(envelope.payload_type(), wire::Payload::SessionReady);
        assert!(flatbuffers::buffer_has_identifier(&ready, "PCAP", true));
        let finished = finished_packet(12, 0.5, None);
        let envelope = packet_envelope(&finished);
        assert_eq!(envelope.version(), 1);
        assert_eq!(envelope.payload_type(), wire::Payload::SessionFinished);
        assert!(flatbuffers::buffer_has_identifier(&finished, "PCAP", true));
    }

    #[test]
    fn latest_frame_output_is_coalesced_before_terminal_completion() {
        let bus = OutputBus::default();
        assert!(!bus.publish_frame(vec![1]));
        assert!(bus.publish_frame(vec![2]));
        bus.publish_terminal(finished_packet(0, 0.0, None)).unwrap();
        assert!(matches!(bus.wait_next(), Some(OutputItem::Packet(_))));
        assert!(bus.wait_next().is_none());
    }

    #[test]
    fn recorder_queue_rejects_batches_after_close_and_bounds_control_count() {
        let queue = RecorderQueue::new();
        for _ in 0..64 {
            queue.push_control(RecorderInput::Stop).unwrap();
        }
        assert!(queue.push_control(RecorderInput::Stop).is_err());
        queue.close();
        assert!(queue.push_control(RecorderInput::Shutdown).is_err());
    }

    #[test]
    fn many_tiny_batches_do_not_consume_terminal_control_capacity() {
        let queue = RecorderQueue::new();
        let mut expected_bytes = 0;
        for t_us in 0..256 {
            let batch = Arc::new(NativeBatch {
                events: vec![native_stream_types::NativeEvent {
                    t_us,
                    x: 0,
                    y: 0,
                    on: t_us % 2 == 0,
                }],
                triggers: Vec::new(),
                sensor_clock_us: t_us,
                received_at: Instant::now(),
                health: None,
            });
            expected_bytes += batch.retained_bytes() + RECORDING_BATCH_HANDOFF_OVERHEAD;
            queue.push_batch(batch).unwrap();
        }
        assert_eq!(queue.pending_bytes(), expected_bytes);
        assert!(expected_bytes < RECORDING_PENDING_BYTES_LIMIT);
        assert!(queue.admission_failure().is_none());
        queue.push_control(RecorderInput::Stop).unwrap();
        queue.push_control(RecorderInput::Shutdown).unwrap();
        for t_us in 0..256 {
            let Some(RecorderItem::Input(RecorderInput::Batch(batch))) = queue.wait_pop() else {
                panic!("admitted batch is missing");
            };
            assert_eq!(batch.sensor_clock_us, t_us);
        }
        assert_eq!(queue.pending_bytes(), 0);
        assert!(matches!(
            queue.wait_pop(),
            Some(RecorderItem::Input(RecorderInput::Stop))
        ));
        assert!(matches!(
            queue.wait_pop(),
            Some(RecorderItem::Input(RecorderInput::Shutdown))
        ));
    }

    #[test]
    fn pending_recording_control_stays_guarded_until_flush_completion() {
        let queue = RecorderQueue::new();
        queue
            .push_control(RecorderInput::Stop)
            .expect("queue recording stop");
        assert!(queue.has_pending_control_operations());
        assert!(matches!(
            queue.wait_pop(),
            Some(RecorderItem::Input(RecorderInput::Stop))
        ));
        assert!(queue.has_pending_control_operations());
        queue.complete_control_operation();
        assert!(!queue.has_pending_control_operations());
    }

    #[test]
    fn pending_start_and_queue_overflow_abort_without_successful_finalization() {
        let scratch = ScratchDirectory::new();
        let path = scratch.path().join("overflow-synthetic-fixture.mcap");
        let queue = Arc::new(RecorderQueue::new());
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = Arc::new(OutputBus::default());
        queue
            .push_control(unavailable_recording_start(path.clone()))
            .expect("queue recording start before recorder worker");
        queue
            .push_batch(oversized_for_queue_batch(100))
            .expect("queue first synthetic batch");
        queue
            .push_batch(oversized_for_queue_batch(200))
            .expect("queue second synthetic batch");
        queue
            .push_control(RecorderInput::Stop)
            .expect("queue stop before overflow becomes visible");
        queue
            .push_control(RecorderInput::Shutdown)
            .expect("queue shutdown before overflow becomes visible");
        let overflow = queue
            .push_batch(oversized_for_queue_batch(300))
            .expect_err("bounded queue rejects a batch beyond its byte budget");
        assert!(overflow.contains("budget"));
        let first_failure = queue
            .take_unreported_failure()
            .expect("first overflow diagnostic is available");
        assert_eq!(first_failure, overflow);
        bus.publish_recording_failure("recording_overflow", &first_failure)
            .unwrap();
        assert!(queue.take_unreported_failure().is_none());
        assert!(
            queue
                .push_control(unavailable_recording_start(
                    scratch.path().join("retry.mcap")
                ))
                .is_err()
        );

        let info = NativeDeviceInfo {
            name: "synthetic-labeled-fixture".into(),
            serial: "recorder-overflow-test".into(),
            width: 32,
            height: 24,
        };
        recorder_worker(
            info,
            Arc::clone(&queue),
            Arc::clone(&stats),
            Arc::clone(&bus),
        );

        let recording = stats
            .lock()
            .expect("worker stats poisoned")
            .recording
            .clone();
        assert_eq!(recording.phase, wire::RecordingPhase::Failed);
        assert!(!recording.finalized);
        assert!(
            recording
                .error
                .as_deref()
                .is_some_and(|message| message.contains("budget"))
        );
        assert!(
            std::fs::metadata(&path)
                .expect("real native MCAP was created")
                .len()
                > 0
        );

        bus.close();
        let mut saw_overflow_error = false;
        let mut recording_error_count = 0;
        let mut saw_failed_diagnostics = false;
        let mut saw_completed_diagnostics = false;
        while let Some(item) = bus.wait_next() {
            match item {
                OutputItem::Packet(packet) => {
                    let envelope = packet_envelope(&packet);
                    if envelope.payload_type() == wire::Payload::SessionError {
                        let error = envelope
                            .payload_as_session_error()
                            .expect("session error payload");
                        if error
                            .category()
                            .is_some_and(|category| category.starts_with("recording_"))
                        {
                            recording_error_count += 1;
                        }
                        saw_overflow_error |= error.category() == Some("recording_overflow");
                    }
                }
                OutputItem::Diagnostics => {
                    let snapshot = stats.lock().expect("worker stats poisoned");
                    let packet = diagnostics_packet(&snapshot, queue.pending_bytes());
                    let diagnostics = packet_envelope(&packet)
                        .payload_as_diagnostics()
                        .expect("diagnostics payload");
                    let recording = diagnostics.recording().expect("recording diagnostics");
                    saw_failed_diagnostics |=
                        recording.phase() == wire::RecordingPhase::Failed && !recording.finalized();
                    saw_completed_diagnostics |=
                        recording.phase() == wire::RecordingPhase::Completed;
                }
            }
        }
        assert!(saw_overflow_error);
        assert_eq!(recording_error_count, 1);
        assert!(saw_failed_diagnostics);
        assert!(!saw_completed_diagnostics);
    }

    #[test]
    fn failed_start_rejects_batches_and_retry_with_a_saturated_output_queue() {
        let scratch = ScratchDirectory::new();
        let path = scratch.path().join("missing-parent/recording.mcap");
        let queued_retry = scratch.path().join("queued-retry.mcap");
        let info = NativeDeviceInfo {
            name: "synthetic-labeled-fixture".into(),
            serial: "failed-start-regression".into(),
            width: 32,
            height: 24,
        };
        let queue = Arc::new(RecorderQueue::new());
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = Arc::new(OutputBus::default());
        for _ in 0..OUTPUT_CONTROL_LIMIT {
            bus.publish_critical(ready_packet(&info, 0)).unwrap();
        }
        assert!(bus.publish_critical(ready_packet(&info, 0)).is_err());
        queue
            .push_control(unavailable_recording_start(path.clone()))
            .unwrap();
        queue
            .push_control(unavailable_recording_start(queued_retry.clone()))
            .unwrap();
        queue.push_control(RecorderInput::Stop).unwrap();
        queue.push_control(RecorderInput::Shutdown).unwrap();
        recorder_worker(
            info,
            Arc::clone(&queue),
            Arc::clone(&stats),
            Arc::clone(&bus),
        );

        let failure = queue
            .admission_failure()
            .expect("failed start blocks admission");
        assert!(failure.contains("could not start native recording"));
        assert_eq!(
            queue.push_batch(oversized_for_queue_batch(1)).unwrap_err(),
            failure
        );
        assert!(
            queue
                .push_control(unavailable_recording_start(path.clone()))
                .is_err()
        );
        assert_eq!(queue.pending_bytes(), 0);
        assert!(!queue.has_pending_control_operations());
        assert!(!path.exists());
        assert!(!queued_retry.exists());
        let recording = stats.lock().unwrap().recording.clone();
        assert_eq!(recording.phase, wire::RecordingPhase::Failed);
        assert!(!recording.finalized);
        assert_eq!(recording.error.as_deref(), Some(failure.as_str()));

        let packet = next_packet(&bus);
        let envelope = packet_envelope(&packet);
        let error = envelope
            .payload_as_session_error()
            .expect("reserved failure packet");
        assert_eq!(error.category(), Some("recording_start"));
        assert_eq!(error.message(), Some(failure.as_str()));
        bus.publish_recording_failure("recording_submit", "duplicate failure")
            .unwrap();
        assert_eq!(
            bus.state.lock().unwrap().critical.len(),
            OUTPUT_CONTROL_LIMIT
        );
        assert!(bus.publish_terminal(finished_packet(0, 0.0, None)).is_err());
        bus.close();
        let mut ordinary_packets = 0;
        while let Some(item) = bus.wait_next() {
            if let OutputItem::Packet(packet) = item {
                assert_eq!(
                    packet_envelope(&packet).payload_type(),
                    wire::Payload::SessionReady
                );
                ordinary_packets += 1;
            }
        }
        assert_eq!(ordinary_packets, OUTPUT_CONTROL_LIMIT);
    }

    #[test]
    fn real_writer_failure_latches_admission_and_reports_one_cause() {
        let scratch = ScratchDirectory::new();
        let path = scratch
            .path()
            .join("invalid-coordinate-synthetic-fixture.mcap");
        let info = NativeDeviceInfo {
            name: "synthetic-labeled-fixture".into(),
            serial: "recorder-failure-test".into(),
            width: 32,
            height: 24,
        };
        let configuration = native_stream_types::NativeRecordingConfiguration {
            attachments: Vec::new(),
            metadata: vec![("source_kind".into(), "synthetic".into())],
        };
        let mut active = NativeRecorder::start(&path, &info, Some(&configuration)).unwrap();
        active
            .submit(Arc::new(NativeBatch {
                events: vec![native_stream_types::NativeEvent {
                    t_us: 1,
                    x: 32,
                    y: 0,
                    on: true,
                }],
                triggers: Vec::new(),
                sensor_clock_us: 1,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        let mut recorder = Some(active);
        let queue = Arc::new(RecorderQueue::new());
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        stats.lock().unwrap().recording.path = Some(path.to_string_lossy().into_owned());
        let bus = Arc::new(OutputBus::default());
        finish_recording(&mut recorder, &stats, &queue, &bus, None);

        let failure = queue.admission_failure().expect("writer failure is sticky");
        assert!(failure.contains("exceeds device geometry"));
        assert!(queue.take_unreported_failure().is_none());
        let (retained, report) = queue.latch_failure("later submission failed".into());
        assert_eq!(retained, failure);
        assert!(!report);
        assert_eq!(
            queue.push_batch(oversized_for_queue_batch(1)).unwrap_err(),
            failure
        );
        assert!(
            queue
                .push_control(unavailable_recording_start(path.clone()))
                .is_err()
        );
        let recording = stats.lock().unwrap().recording.clone();
        assert_eq!(recording.phase, wire::RecordingPhase::Failed);
        assert_eq!(recording.error.as_deref(), Some(failure.as_str()));
        assert!(!recording.finalized);
        assert!(recorder.is_none());
        assert_eq!(recording.path.as_deref(), path.to_str());
        assert_eq!(
            recording.bytes_written,
            std::fs::metadata(&path).unwrap().len()
        );
        assert!(recording.bytes_written > 0);

        bus.close();
        let mut error_categories = Vec::new();
        while let Some(item) = bus.wait_next() {
            if let OutputItem::Packet(packet) = item {
                let envelope = packet_envelope(&packet);
                if let Some(error) = envelope.payload_as_session_error() {
                    error_categories.push(error.category().unwrap().to_owned());
                }
            }
        }
        assert_eq!(error_categories, vec!["recording_finish"]);
    }
}
