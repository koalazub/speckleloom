use std::{
    collections::{BTreeMap, VecDeque},
    env, io,
    os::unix::thread::JoinHandleExt,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use capture_protocol_core::{configuration, read_packet, recording_context, wire};
use native_camera::{
    CameraModelId, CameraOpenError, HotPixelBaselineReport as NativeHotPixelReport,
    HotPixelBaselineStatus as NativeHotPixelStatus, HotPixelCandidate, HotPixelDetector,
    NATIVE_TRANSPORT_BUDGET, NativeAcquisitionError, NativeCamera, NativeCameraRead,
    NativeConfigurationCallStatus, NativeConfigurationError, NativeConfigurationSubmission,
    NativeConfigurationTicket, NativeRawAdmissionFailure, NativeRawAdmissionFailureKind,
    NativeRawBlockReceipt, NativeRawBlockSink, NativeRawSinkTelemetry, NativeSensorConfiguration,
    NativeTransportBudget, NativeTransportTelemetry, open_camera, open_camera_with_configuration,
};
use native_piezo::PiezoReader;
use native_preview::{LatestSlot, NativePreview, RetainedBytes};
use native_raw_evt3::{
    AdmissionError, AttachmentKind, HostReceipt, IncompleteReason, ManifestEntry,
    RawEvt3Attachment, RawEvt3Outcome, RawEvt3PoolConfig, RawEvt3Receipt, RawEvt3Spec,
    RawEvt3Writer, SensorClockStartMicros, SensorGeometry, SourceIdentity, SourceKind, SourceModel,
};
use native_recording::{
    NativeRecorder, NativeRecordingPhase, NativeRecordingStats, discard_incomplete_output,
};
use native_stream_types::{
    HotPixelDetectionProfile, HotPixelProfile, MAX_NATIVE_BATCH_EVENTS, MAX_NATIVE_RECORDING_BYTES,
    NativeBatch, NativeDeviceInfo, NativePreviewFrame, NativeRecordingConfiguration, PiezoBatch,
    PixelMaskEncoding, PixelMaskProfile, PixelMaskSupport,
};
use prophesee_events::raw_evt3::{
    DerivationOptions, checkpoint_sidecar_path, derive_raw_evt3_container,
};
use prophesee_events::signals::SignalConfig;
use sha2::{Digest, Sha256};

const MAX_ENVELOPE_BYTES: usize = capture_protocol_core::MAX_ENVELOPE_BYTES;
const MAX_CONTROL_PATH_BYTES: usize = 4096;
const OUTPUT_CONTROL_LIMIT: usize = 32;
const RECORDING_PENDING_BYTES_LIMIT: usize = MAX_NATIVE_RECORDING_BYTES / 4;
const RECORDER_START_CONFIGURATION_BYTES_LIMIT: usize = MAX_NATIVE_RECORDING_BYTES / 4;
const RECORDER_QUEUE_CONTROL_LIMIT: usize = 64;
const RECORDER_QUEUE_FAILURE_RESERVE: usize = 3;
const RECORDING_BATCH_HANDOFF_OVERHEAD: usize =
    2 * std::mem::size_of::<RecorderInput>() + 2 * std::mem::size_of::<usize>();
const RECORDER_ERROR_BYTES_LIMIT: usize = 1024;
const RECORDER_QUEUE_CAPACITY: usize = RECORDING_PENDING_BYTES_LIMIT
    / (std::mem::size_of::<NativeBatch>() + RECORDING_BATCH_HANDOFF_OVERHEAD)
    + RECORDER_QUEUE_CONTROL_LIMIT
    + RECORDER_QUEUE_FAILURE_RESERVE
    + 1;
const RECORDER_QUEUE_FIXED_RESERVE_BYTES: usize = std::mem::size_of::<RecorderQueue>()
    + (RECORDER_QUEUE_CONTROL_LIMIT + RECORDER_QUEUE_FAILURE_RESERVE + 4)
        * RECORDER_ERROR_BYTES_LIMIT;
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
const OUTPUT_STALL_TIMEOUT: Duration = Duration::from_secs(3);
const DIAGNOSTICS_MIN_INTERVAL: Duration = Duration::from_millis(150);
const LIVE_SIGNAL_CONFIG: SignalConfig = SignalConfig::DEFAULT;

type SessionWake = Arc<dyn Fn() + Send + Sync>;

#[path = "../native_configuration.rs"]
mod native_configuration;
#[path = "../native_display_policy.rs"]
mod native_display_policy;

#[path = "../runtime_paths.rs"]
mod backend_paths;
#[path = "../native_cleanup_owner.rs"]
mod native_cleanup_owner;
#[path = "../native_rerun.rs"]
mod native_rerun;
#[cfg(test)]
#[path = "../native_capture_rerun_tests.rs"]
mod rerun_integration_tests;
#[path = "../unix_lifecycle.rs"]
mod unix_lifecycle;

struct InterruptNotifications {
    stopping: Arc<AtomicBool>,
    wake: Arc<Mutex<Option<SessionWake>>>,
    worker: Option<thread::JoinHandle<()>>,
    previous_mask: libc::sigset_t,
}

impl InterruptNotifications {
    fn new() -> Result<Self, String> {
        let mut signals = unsafe { std::mem::zeroed::<libc::sigset_t>() };
        let mut previous_mask = unsafe { std::mem::zeroed::<libc::sigset_t>() };
        unsafe {
            libc::sigemptyset(&mut signals);
            libc::sigaddset(&mut signals, libc::SIGINT);
        }
        let result =
            unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &signals, &mut previous_mask) };
        if result != 0 {
            return Err(format!(
                "cannot block SIGINT for the notification worker: {}",
                io::Error::from_raw_os_error(result)
            ));
        }
        let stopping = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(Mutex::new(None::<SessionWake>));
        let worker_stopping = Arc::clone(&stopping);
        let worker_wake = Arc::clone(&wake);
        let worker = match thread::Builder::new()
            .name("native-interrupt-notifications".into())
            .spawn(move || {
                loop {
                    let mut signal = 0;
                    let result = unsafe { libc::sigwait(&signals, &mut signal) };
                    if worker_stopping.load(Ordering::Acquire) {
                        break;
                    }
                    if result != 0 || signal == libc::SIGINT {
                        INTERRUPTED.store(true, Ordering::Release);
                    }
                    let notify = worker_wake
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
                    if let Some(notify) = notify {
                        notify();
                    }
                    if result != 0 {
                        break;
                    }
                }
            }) {
            Ok(worker) => worker,
            Err(error) => {
                unsafe {
                    libc::pthread_sigmask(libc::SIG_SETMASK, &previous_mask, std::ptr::null_mut());
                }
                return Err(format!("cannot start interrupt notifications: {error}"));
            }
        };
        Ok(Self {
            stopping,
            wake,
            worker: Some(worker),
            previous_mask,
        })
    }

    fn set_wake(&self, wake: SessionWake) {
        *self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(wake);
        if INTERRUPTED.load(Ordering::Acquire) {
            let notify = self
                .wake
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(notify) = notify {
                notify();
            }
        }
    }
}

impl Drop for InterruptNotifications {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            unsafe {
                libc::pthread_kill(worker.as_pthread_t(), libc::SIGINT);
            }
            let _ = worker.join();
        }
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous_mask, std::ptr::null_mut());
        }
    }
}

pub(crate) struct DisplayCadence {
    interval: Duration,
    next_frame: Instant,
    previous_publication: Option<Instant>,
}

impl DisplayCadence {
    pub(crate) fn new(target_fps: u16, now: Instant) -> Self {
        Self {
            interval: Duration::from_secs_f64(1.0 / f64::from(target_fps.max(1))),
            next_frame: now,
            previous_publication: None,
        }
    }

    pub(crate) fn set_target_fps(&mut self, target_fps: u16, now: Instant) {
        self.interval = Duration::from_secs_f64(1.0 / f64::from(target_fps.max(1)));
        self.next_frame = self
            .previous_publication
            .map_or(now, |previous| previous + self.interval);
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.next_frame
    }

    fn is_due(&self, now: Instant) -> bool {
        now >= self.next_frame
    }

    pub(crate) fn published(&mut self, now: Instant) -> f64 {
        let fps = self
            .previous_publication
            .and_then(|previous| now.checked_duration_since(previous))
            .filter(|duration| !duration.is_zero())
            .map_or(0.0, |duration| 1.0 / duration.as_secs_f64());
        self.previous_publication = Some(now);
        self.next_frame = now + self.interval;
        fps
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
    applied_generation: u64,
    applied_settings: Option<configuration::VisualizationSettings>,
    display_policy: Option<native_display_policy::AppliedDisplay>,
    error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct RawRecordingStats {
    path: Option<String>,
    bytes_written: u64,
    blocks_admitted: u64,
    blocks_written: u64,
    finalized: bool,
    outcome: wire::RecordingOutcome,
    error: Option<String>,
}

impl RawRecordingStats {
    fn state(&self) -> RawTrialState {
        if self.path.is_none() {
            RawTrialState::Absent
        } else if self.finalized {
            RawTrialState::Complete
        } else if matches!(
            self.outcome,
            wire::RecordingOutcome::FailedIncomplete | wire::RecordingOutcome::AbortedIncomplete
        ) {
            RawTrialState::Incomplete
        } else {
            RawTrialState::Active
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RawTrialState {
    Absent,
    Active,
    Complete,
    Incomplete,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DerivedMcapPhase {
    #[default]
    Idle,
    Starting,
    Live,
    LiveUnavailable,
    Finalizing,
    DerivingFromRaw,
    Complete,
    Unavailable,
    Failed {
        outcome: wire::RecordingOutcome,
    },
}

impl DerivedMcapPhase {
    fn wire_phase(self) -> wire::DerivedMcapPhase {
        match self {
            Self::Idle => wire::DerivedMcapPhase::Idle,
            Self::Starting | Self::Live | Self::Failed { .. } => wire::DerivedMcapPhase::Live,
            Self::LiveUnavailable => wire::DerivedMcapPhase::LiveUnavailable,
            Self::Finalizing => wire::DerivedMcapPhase::Live,
            Self::DerivingFromRaw => wire::DerivedMcapPhase::DerivingFromRaw,
            Self::Complete => wire::DerivedMcapPhase::Complete,
            Self::Unavailable => wire::DerivedMcapPhase::Unavailable,
        }
    }

    fn summary_label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Live => "live",
            Self::LiveUnavailable => "live_unavailable",
            Self::Finalizing => "finalizing",
            Self::DerivingFromRaw => "deriving_from_raw",
            Self::Complete => "complete",
            Self::Unavailable => "unavailable",
            Self::Failed { .. } => "failed",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct DerivedMcapStats {
    phase: DerivedMcapPhase,
    path: Option<String>,
    events_written: u64,
    triggers_written: u64,
    bytes_written: u64,
    queue_bytes: usize,
    high_water_bytes: usize,
    live_failures: u64,
    admission_failures: u64,
    recovery_attempts: u32,
    derivation_elapsed_ms: u64,
    error: Option<String>,
    piezo_samples_written: u64,
}

impl DerivedMcapStats {
    fn live_progress(&mut self, snapshot: &NativeRecordingStats) {
        self.events_written = snapshot.events_written;
        self.triggers_written = snapshot.triggers_written;
        self.piezo_samples_written = snapshot.piezo_samples_written;
        self.bytes_written = snapshot.bytes_written;
        self.queue_bytes = snapshot.queue_bytes;
        self.high_water_bytes = self.high_water_bytes.max(snapshot.queue_high_water_bytes);
        if snapshot.phase == NativeRecordingPhase::Failed {
            self.live_unavailable(
                snapshot
                    .error
                    .clone()
                    .unwrap_or_else(|| "native MCAP writer failed".into()),
            );
        }
    }

    fn live_unavailable(&mut self, reason: String) {
        if !matches!(
            self.phase,
            DerivedMcapPhase::LiveUnavailable
                | DerivedMcapPhase::DerivingFromRaw
                | DerivedMcapPhase::Complete
                | DerivedMcapPhase::Unavailable
        ) {
            self.live_failures = self.live_failures.saturating_add(1);
            if reason.contains("admission") {
                self.admission_failures = self.admission_failures.saturating_add(1);
            }
        }
        self.phase = DerivedMcapPhase::LiveUnavailable;
        self.error = Some(reason);
        self.queue_bytes = 0;
    }

    fn begin_derivation(&mut self) {
        self.phase = DerivedMcapPhase::DerivingFromRaw;
        self.recovery_attempts = self.recovery_attempts.saturating_add(1);
        self.error = None;
        self.queue_bytes = 0;
    }

    fn derivation_complete(&mut self, report: &prophesee_events::raw_evt3::RawDerivationReport) {
        self.phase = DerivedMcapPhase::Complete;
        self.events_written = report.event_count;
        self.triggers_written = report.trigger_count;
        self.bytes_written = report.output_bytes;
        self.queue_bytes = 0;
        self.error = None;
    }

    fn derivation_failed(&mut self, reason: String) {
        self.phase = DerivedMcapPhase::Unavailable;
        self.error = Some(reason);
    }

    fn is_complete(&self) -> bool {
        self.phase == DerivedMcapPhase::Complete
    }

    fn is_unavailable(&self) -> bool {
        matches!(
            self.phase,
            DerivedMcapPhase::LiveUnavailable | DerivedMcapPhase::Unavailable
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RecordingLifecycle {
    #[default]
    Idle,
    Starting,
    Recording,
    Flushing,
    Completed,
    Failed {
        outcome: wire::RecordingOutcome,
    },
}

impl RecordingLifecycle {
    fn project(raw: &RawRecordingStats, derived: &DerivedMcapStats) -> Self {
        match raw.state() {
            RawTrialState::Absent => match derived.phase {
                DerivedMcapPhase::Idle => Self::Idle,
                DerivedMcapPhase::Starting => Self::Starting,
                DerivedMcapPhase::Live | DerivedMcapPhase::DerivingFromRaw => Self::Recording,
                DerivedMcapPhase::Finalizing => Self::Flushing,
                DerivedMcapPhase::Complete => Self::Completed,
                DerivedMcapPhase::LiveUnavailable | DerivedMcapPhase::Unavailable => Self::Failed {
                    outcome: wire::RecordingOutcome::FailedIncomplete,
                },
                DerivedMcapPhase::Failed { outcome } => Self::Failed { outcome },
            },
            RawTrialState::Active => Self::Recording,
            RawTrialState::Incomplete => Self::Failed {
                outcome: raw.outcome,
            },
            RawTrialState::Complete => match derived.phase {
                DerivedMcapPhase::Idle
                | DerivedMcapPhase::Complete
                | DerivedMcapPhase::Unavailable => Self::Completed,
                DerivedMcapPhase::Starting
                | DerivedMcapPhase::Live
                | DerivedMcapPhase::LiveUnavailable
                | DerivedMcapPhase::Finalizing
                | DerivedMcapPhase::DerivingFromRaw
                | DerivedMcapPhase::Failed { .. } => Self::Flushing,
            },
        }
    }

    fn phase(self) -> wire::RecordingPhase {
        match self {
            Self::Idle => wire::RecordingPhase::Idle,
            Self::Starting => wire::RecordingPhase::Starting,
            Self::Recording => wire::RecordingPhase::Recording,
            Self::Flushing => wire::RecordingPhase::Flushing,
            Self::Completed => wire::RecordingPhase::Completed,
            Self::Failed { .. } => wire::RecordingPhase::Failed,
        }
    }

    fn outcome(self) -> wire::RecordingOutcome {
        match self {
            Self::Flushing | Self::Completed => wire::RecordingOutcome::Completed,
            Self::Failed { outcome } => outcome,
            Self::Idle | Self::Starting | Self::Recording => wire::RecordingOutcome::Unknown,
        }
    }

    fn finalized(self) -> bool {
        self == Self::Completed
    }
}

#[derive(Clone, Default, PartialEq)]
struct RecordingStats {
    lifecycle: RecordingLifecycle,
    path: Option<String>,
    error: Option<String>,
    raw: RawRecordingStats,
    derived: DerivedMcapStats,
}

impl RecordingStats {
    fn project_lifecycle(&mut self) {
        self.lifecycle = RecordingLifecycle::project(&self.raw, &self.derived);
    }

    fn phase(&self) -> wire::RecordingPhase {
        self.lifecycle.phase()
    }

    fn outcome(&self) -> wire::RecordingOutcome {
        self.lifecycle.outcome()
    }

    fn finalized(&self) -> bool {
        self.lifecycle.finalized()
    }
}

#[derive(Default)]
struct StreamStats {
    acquisition: AcquisitionStats,
    preview: PreviewStats,
    recording: RecordingStats,
    visualization: VisualizationStats,
    piezo: PiezoStats,
}

#[derive(Clone, Default, PartialEq)]
struct PiezoStats {
    phase: wire::PiezoPhase,
    port: Option<String>,
    message: Option<String>,
    samples_received: u64,
}

#[derive(Clone, Default, PartialEq)]
struct VisualizationStats {
    generation: u64,
    phase: wire::VisualizationPhase,
    sampled_events: u64,
    skipped_batches: u64,
    queue_bytes: usize,
    error: Option<String>,
}

enum OutputItem {
    Packet(Vec<u8>),
    Diagnostics(DiagnosticsTicket),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiagnosticsPriority {
    Coalesced,
    Forced,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DiagnosticsCounters {
    requested: u64,
    published: u64,
    coalesced: u64,
    forced: u64,
}

impl DiagnosticsCounters {
    fn render(&self) -> String {
        format!(
            "diagnostics_requested={} diagnostics_published={} diagnostics_coalesced={} diagnostics_forced={}",
            self.requested, self.published, self.coalesced, self.forced
        )
    }
}

#[derive(Clone, Copy, Debug)]
struct DiagnosticsTicket {
    generation: u64,
    forced: bool,
}

struct PendingDiagnostics {
    forced: bool,
    due_at: Instant,
}

#[derive(Default)]
enum DiagnosticsSchedule {
    #[default]
    Idle,
    Pending(PendingDiagnostics),
    InFlight {
        generation: u64,
        pending: Option<PendingDiagnostics>,
    },
}

#[derive(Default)]
struct DiagnosticsCoalescer {
    schedule: DiagnosticsSchedule,
    requested_generation: u64,
    last_published: Option<Instant>,
    counters: DiagnosticsCounters,
}

impl DiagnosticsCoalescer {
    fn request(&mut self, now: Instant, priority: DiagnosticsPriority) {
        self.requested_generation = self.requested_generation.saturating_add(1);
        self.counters.requested = self.counters.requested.saturating_add(1);
        let forced = priority == DiagnosticsPriority::Forced;
        match &mut self.schedule {
            DiagnosticsSchedule::Idle => {
                self.schedule = DiagnosticsSchedule::Pending(PendingDiagnostics {
                    forced,
                    due_at: if forced { now } else { self.open_at(now) },
                });
            }
            DiagnosticsSchedule::Pending(pending) => {
                self.counters.coalesced = self.counters.coalesced.saturating_add(1);
                if forced {
                    pending.forced = true;
                    pending.due_at = now;
                }
            }
            DiagnosticsSchedule::InFlight {
                generation,
                pending,
            } => {
                let generation = *generation;
                match pending {
                    Some(pending) => {
                        self.counters.coalesced = self.counters.coalesced.saturating_add(1);
                        if forced {
                            pending.forced = true;
                            pending.due_at = now;
                        }
                    }
                    None => {
                        self.schedule = DiagnosticsSchedule::InFlight {
                            generation,
                            pending: Some(PendingDiagnostics {
                                forced,
                                due_at: now,
                            }),
                        };
                    }
                }
            }
        }
    }

    fn open_at(&self, now: Instant) -> Instant {
        self.last_published.map_or(now, |previous| {
            previous
                .checked_add(DIAGNOSTICS_MIN_INTERVAL)
                .unwrap_or(now)
                .max(now)
        })
    }

    fn take(&mut self, now: Instant) -> Option<DiagnosticsTicket> {
        let DiagnosticsSchedule::Pending(pending) = &self.schedule else {
            return None;
        };
        if now < pending.due_at {
            return None;
        }
        let ticket = DiagnosticsTicket {
            generation: self.requested_generation,
            forced: pending.forced,
        };
        self.schedule = DiagnosticsSchedule::InFlight {
            generation: ticket.generation,
            pending: None,
        };
        Some(ticket)
    }

    fn complete(&mut self, now: Instant, ticket: DiagnosticsTicket) {
        let DiagnosticsSchedule::InFlight {
            generation,
            pending,
        } = std::mem::take(&mut self.schedule)
        else {
            debug_assert!(false);
            return;
        };
        debug_assert_eq!(generation, ticket.generation);
        self.counters.published = self.counters.published.saturating_add(1);
        if ticket.forced {
            self.counters.forced = self.counters.forced.saturating_add(1);
        }
        self.last_published = Some(now);
        self.schedule = match pending {
            Some(mut pending) => {
                if !pending.forced {
                    pending.due_at = self.open_at(now);
                }
                DiagnosticsSchedule::Pending(pending)
            }
            None => DiagnosticsSchedule::Idle,
        };
    }

    fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let due_at = match &self.schedule {
            DiagnosticsSchedule::Idle => None,
            DiagnosticsSchedule::Pending(pending) => Some(pending.due_at),
            DiagnosticsSchedule::InFlight { pending, .. } => {
                pending.as_ref().map(|pending| pending.due_at)
            }
        }?;
        (due_at > now).then_some(due_at)
    }

    fn flush(&mut self, now: Instant) {
        match &mut self.schedule {
            DiagnosticsSchedule::Pending(pending) => pending.due_at = now,
            DiagnosticsSchedule::InFlight {
                pending: Some(pending),
                ..
            } => pending.due_at = now,
            DiagnosticsSchedule::Idle | DiagnosticsSchedule::InFlight { pending: None, .. } => {}
        }
    }

    fn clear(&mut self) {
        self.schedule = DiagnosticsSchedule::Idle;
    }

    fn counters(&self) -> DiagnosticsCounters {
        self.counters
    }

    #[cfg(test)]
    fn pending_forced(&self) -> bool {
        match &self.schedule {
            DiagnosticsSchedule::Pending(pending) => pending.forced,
            DiagnosticsSchedule::InFlight {
                pending: Some(pending),
                ..
            } => pending.forced,
            DiagnosticsSchedule::Idle | DiagnosticsSchedule::InFlight { pending: None, .. } => {
                false
            }
        }
    }
}

#[derive(Default)]
enum FailurePublication {
    #[default]
    None,
    Pending(Vec<u8>),
    Reported,
}

#[derive(Default)]
struct OutputState {
    critical: VecDeque<Vec<u8>>,
    recording_failure: FailurePublication,
    diagnostics: DiagnosticsCoalescer,
    frame: Option<Vec<u8>>,
    piezo: Option<Vec<u8>>,
    terminal: Option<Vec<u8>>,
    output_error: Option<String>,
    drain_deadline: Option<Instant>,
    lifecycle: QueueLifecycle,
}

#[derive(Default)]
struct OutputBus {
    state: Mutex<OutputState>,
    changed: Condvar,
    wake: Mutex<Option<SessionWake>>,
    session_generation: AtomicU64,
    diagnostic_sequence: AtomicU64,
}

impl OutputBus {
    fn set_wake(&self, wake: SessionWake) {
        *self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(wake);
    }

    fn set_session_generation(&self, generation: u64) {
        self.session_generation.store(generation, Ordering::Relaxed);
    }

    fn next_diagnostic_tag(&self) -> (u64, u64) {
        (
            self.session_generation.load(Ordering::Relaxed),
            self.diagnostic_sequence.fetch_add(1, Ordering::Relaxed) + 1,
        )
    }

    fn wake_session(&self) {
        let wake = self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    fn output_failed(&self, error: String) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.output_error.get_or_insert(error);
        state.lifecycle = QueueLifecycle::Closed;
        self.changed.notify_all();
        drop(state);
        self.wake_session();
    }

    fn output_error(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .output_error
            .clone()
    }

    fn write_deadline(&self, initial: Instant) -> Instant {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain_deadline
            .map_or(initial, |deadline| initial.min(deadline))
    }

    fn clear_frame(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .frame = None;
    }
    fn publish_recording_failure(&self, category: &str, message: &str) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return Err("worker output is closed".into());
        }
        if matches!(state.recording_failure, FailurePublication::None) {
            let bounded = message.chars().take(512).collect::<String>();
            state.recording_failure = FailurePublication::Pending(error_packet(category, &bounded));
            state
                .diagnostics
                .request(Instant::now(), DiagnosticsPriority::Forced);
            self.changed.notify_one();
        }
        Ok(())
    }

    fn publish_critical(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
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
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return Err("worker output is closed".into());
        }
        state.frame = None;
        state.piezo = None;
        state.diagnostics.clear();
        state.terminal = Some(packet);
        state.lifecycle = QueueLifecycle::Closed;
        state.drain_deadline = Some(Instant::now() + native_cleanup_owner::CLEANUP_BUDGET);
        self.changed.notify_all();
        Ok(())
    }

    fn request_diagnostics(&self) {
        self.request_diagnostics_with(DiagnosticsPriority::Coalesced);
    }

    fn force_diagnostics(&self) {
        self.request_diagnostics_with(DiagnosticsPriority::Forced);
    }

    fn request_diagnostics_with(&self, priority: DiagnosticsPriority) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return;
        }
        state.diagnostics.request(Instant::now(), priority);
        self.changed.notify_one();
    }

    fn complete_diagnostics(&self, ticket: DiagnosticsTicket) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.diagnostics.complete(Instant::now(), ticket);
    }

    fn diagnostics_counters(&self) -> DiagnosticsCounters {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .diagnostics
            .counters()
    }

    #[cfg(test)]
    fn diagnostics_pending_forced(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .diagnostics
            .pending_forced()
    }

    fn publish_frame(&self, packet: Vec<u8>) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return false;
        }
        let replaced = state.frame.replace(packet).is_some();
        self.changed.notify_one();
        replaced
    }

    fn publish_piezo(&self, packet: Vec<u8>) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return false;
        }
        let replaced = state.piezo.replace(packet).is_some();
        self.changed.notify_one();
        replaced
    }

    fn close(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.lifecycle = QueueLifecycle::Closed;
        state
            .drain_deadline
            .get_or_insert_with(|| Instant::now() + native_cleanup_owner::CLEANUP_BUDGET);
        self.changed.notify_all();
    }

    fn wait_next(&self) -> Option<OutputItem> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if let FailurePublication::Pending(packet) = &state.recording_failure {
                let packet = packet.clone();
                state.recording_failure = FailurePublication::Reported;
                return Some(OutputItem::Packet(packet));
            }
            if let Some(packet) = state.critical.pop_front() {
                return Some(OutputItem::Packet(packet));
            }
            if let Some(packet) = state.terminal.take() {
                return Some(OutputItem::Packet(packet));
            }
            if let Some(packet) = state.frame.take() {
                return Some(OutputItem::Packet(packet));
            }
            if let Some(packet) = state.piezo.take() {
                return Some(OutputItem::Packet(packet));
            }
            let now = Instant::now();
            if state.lifecycle == QueueLifecycle::Closed {
                state.diagnostics.flush(now);
            }
            if let Some(ticket) = state.diagnostics.take(now) {
                return Some(OutputItem::Diagnostics(ticket));
            }
            if state.lifecycle == QueueLifecycle::Closed {
                return None;
            }
            let deadline = state.diagnostics.next_deadline(now);
            state = match deadline {
                Some(deadline) => {
                    let timeout = deadline.saturating_duration_since(now);
                    self.changed
                        .wait_timeout(state, timeout)
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .0
                }
                None => self
                    .changed
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            };
        }
    }
}

#[derive(Clone)]
struct PreviewSettings {
    accumulation_ms: u32,
    target_fps: u16,
    paused: bool,
    generation: u64,
    display_mode: wire::DisplayMode,
    display_preset: wire::DisplayPreset,
}

impl PreviewSettings {
    fn visualization(&self) -> configuration::VisualizationSettings {
        configuration::VisualizationSettings {
            accumulation_ms: self.accumulation_ms,
            target_fps: self.target_fps,
            display_mode: self.display_mode,
            display_preset: self.display_preset,
            sampling_policy: wire::VisualizationSamplingPolicy::ReplaceLatest,
        }
    }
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
    Piezo(Arc<PiezoBatch>),
    Stop,
    Abort(String),
    Shutdown,
}

enum RecorderItem {
    Input(RecorderInput),
    WriterStatus,
}

#[derive(Clone, Debug)]
enum AdmissionFailure {
    None,
    Pending(String),
    Reported(String),
}

impl AdmissionFailure {
    fn message(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Pending(message) | Self::Reported(message) => Some(message),
        }
    }

    fn report(&mut self, error: String) -> (String, bool) {
        match self {
            Self::None => {
                let message = bounded_recording_error(error);
                *self = Self::Reported(message.clone());
                (message, true)
            }
            Self::Pending(message) => {
                let message = message.clone();
                *self = Self::Reported(message.clone());
                (message, true)
            }
            Self::Reported(message) => (message.clone(), false),
        }
    }

    fn take_unreported(&mut self) -> Option<String> {
        match self {
            Self::Pending(message) => {
                let message = message.clone();
                *self = Self::Reported(message.clone());
                Some(message)
            }
            Self::None | Self::Reported(_) => None,
        }
    }

    fn ensure(&mut self, error: String) -> String {
        match self {
            Self::None => {
                let message = bounded_recording_error(error);
                *self = Self::Pending(message.clone());
                message
            }
            Self::Pending(message) | Self::Reported(message) => message.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum QueueLifecycle {
    #[default]
    Open,
    Closed,
}

struct RecorderQueueState {
    items: VecDeque<RecorderInput>,
    queued_bytes: usize,
    queued_configuration_bytes: usize,
    recording_start_reserved: bool,
    pending_control_operations: usize,
    admission_failure: AdmissionFailure,
    writer_status_pending: bool,
    lifecycle: QueueLifecycle,
}

struct RecorderQueue {
    state: Mutex<RecorderQueueState>,
    changed: Condvar,
}

impl RecorderQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(RecorderQueueState {
                items: VecDeque::with_capacity(RECORDER_QUEUE_CAPACITY),
                queued_bytes: 0,
                queued_configuration_bytes: 0,
                recording_start_reserved: false,
                pending_control_operations: 0,
                admission_failure: AdmissionFailure::None,
                writer_status_pending: false,
                lifecycle: QueueLifecycle::Open,
            }),
            changed: Condvar::new(),
        }
    }

    fn push_control(&self, input: RecorderInput) -> Result<(), String> {
        let input = match input {
            RecorderInput::Abort(error) => RecorderInput::Abort(bounded_recording_error(error)),
            RecorderInput::Batch(_) | RecorderInput::Piezo(_) => {
                return Err("recording batches require byte-accounted admission".into());
            }
            other => other,
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return Err("recording queue is closed".into());
        }
        if matches!(&input, RecorderInput::Start(..))
            && let Some(error) = state.admission_failure.message()
        {
            return Err(format!(
                "recording start rejected after queue failure: {error}"
            ));
        }
        if matches!(&input, RecorderInput::Start(..)) && state.recording_start_reserved {
            return Err("a recording start is already pending or active".into());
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
        let terminal_after_failure = state.admission_failure.message().is_some()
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
        if matches!(&input, RecorderInput::Start(..)) {
            state.recording_start_reserved = true;
        }
        state.items.push_back(input);
        self.changed.notify_one();
        Ok(())
    }

    fn push_batch(&self, batch: Arc<NativeBatch>) -> Result<(), String> {
        let bytes = batch
            .retained_bytes()
            .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return Err("recording queue is closed".into());
        }
        if let Some(error) = state.admission_failure.message() {
            return Err(error.to_owned());
        }
        if bytes > RECORDING_PENDING_BYTES_LIMIT
            || state.queued_bytes.saturating_add(bytes) > RECORDING_PENDING_BYTES_LIMIT
        {
            let error = format!(
                "lossless recording pending data exceeded its {}-byte budget",
                RECORDING_PENDING_BYTES_LIMIT
            );
            state.admission_failure = AdmissionFailure::Pending(error.clone());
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

    fn push_piezo(&self, batch: Arc<PiezoBatch>) -> Result<(), String> {
        let bytes = batch
            .retained_bytes()
            .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return Err("recording queue is closed".into());
        }
        if let Some(error) = state.admission_failure.message() {
            return Err(error.to_owned());
        }
        if bytes > RECORDING_PENDING_BYTES_LIMIT
            || state.queued_bytes.saturating_add(bytes) > RECORDING_PENDING_BYTES_LIMIT
        {
            let error = format!(
                "lossless recording pending data exceeded its {}-byte budget",
                RECORDING_PENDING_BYTES_LIMIT
            );
            state.admission_failure = AdmissionFailure::Pending(error.clone());
            state.items.push_back(RecorderInput::Abort(error.clone()));
            state.pending_control_operations = state.pending_control_operations.saturating_add(1);
            self.changed.notify_one();
            return Err(error);
        }
        state.queued_bytes = state.queued_bytes.saturating_add(bytes);
        state.items.push_back(RecorderInput::Piezo(batch));
        self.changed.notify_one();
        Ok(())
    }

    fn pending_bytes(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .queued_bytes
    }

    fn external_reserve_bytes(&self, info: &NativeDeviceInfo) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        RECORDING_PENDING_BYTES_LIMIT
            .saturating_add(state.queued_configuration_bytes)
            .saturating_add(
                state
                    .items
                    .capacity()
                    .saturating_mul(std::mem::size_of::<RecorderInput>()),
            )
            .saturating_add(RECORDER_QUEUE_FIXED_RESERVE_BYTES)
            .saturating_add(std::mem::size_of::<NativeDeviceInfo>())
            .saturating_add(info.name.capacity())
            .saturating_add(info.serial.capacity())
    }

    fn complete_batch_operation(&self, bytes: usize) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.queued_bytes = state.queued_bytes.saturating_sub(bytes);
    }

    fn complete_start_operation(&self, started: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.queued_configuration_bytes = 0;
        state.recording_start_reserved = started;
        state.pending_control_operations = state.pending_control_operations.saturating_sub(1);
        self.changed.notify_all();
    }

    fn release_recording_start(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .recording_start_reserved = false;
    }

    fn notify_writer_status(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.writer_status_pending = true;
        self.changed.notify_one();
    }

    fn has_pending_control_operations(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pending_control_operations
            != 0
    }

    fn complete_control_operation(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.pending_control_operations = state.pending_control_operations.saturating_sub(1);
        self.changed.notify_all();
    }

    fn latch_failure(&self, error: String) -> (String, bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let result = state.admission_failure.report(error);
        self.changed.notify_all();
        result
    }

    fn take_unreported_failure(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .admission_failure
            .take_unreported()
    }

    fn admission_failure(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .admission_failure
            .message()
            .map(str::to_owned)
    }

    #[cfg(test)]
    fn close(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.lifecycle = QueueLifecycle::Closed;
        self.changed.notify_all();
    }

    fn close_for_shutdown(&self, error: Option<String>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return;
        }
        let terminal = match error {
            Some(error) => RecorderInput::Abort(state.admission_failure.ensure(error)),
            None => RecorderInput::Shutdown,
        };
        state.items.push_back(terminal);
        state.pending_control_operations = state.pending_control_operations.saturating_add(1);
        state.lifecycle = QueueLifecycle::Closed;
        self.changed.notify_all();
    }

    fn wait_pop(&self) -> Option<RecorderItem> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if state.writer_status_pending {
                state.writer_status_pending = false;
                return Some(RecorderItem::WriterStatus);
            }
            if let Some(item) = state.items.pop_front() {
                return Some(RecorderItem::Input(item));
            }
            if state.lifecycle == QueueLifecycle::Closed {
                return None;
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

fn bounded_recording_error(error: String) -> String {
    let mut length = error.len().min(RECORDER_ERROR_BYTES_LIMIT);
    while !error.is_char_boundary(length) {
        length -= 1;
    }
    error[..length].to_owned()
}

#[derive(Clone, Debug)]
enum WorkerCommand {
    StartRecording(PathBuf, u32, recording_context::RecordingContext),
    StopRecording,
    PausePreview,
    ResumePreview,
    EnableRerun,
    #[cfg(test)]
    RecordRerun(PathBuf),
    DisableRerun,
    Configure(configuration::ConfigurationState),
    Reconnect(configuration::ConfigurationState),
    StartHotPixelBaseline(u64),
    StopHotPixelBaseline(u64),
    Shutdown,
    Unsupported(String),
    Fatal(String),
}

struct PendingSensorConfiguration {
    ticket: NativeConfigurationTicket,
    requested: configuration::ConfigurationState,
    previous: configuration::ConfigurationState,
}

struct PendingDisplayConfiguration {
    generation: u64,
    requested: configuration::ConfigurationState,
    previous: configuration::ConfigurationState,
}

fn ready_packet(info: &NativeDeviceInfo, sensor_clock_us: u64) -> Vec<u8> {
    capture_protocol_core::encode_session_ready(
        capture_protocol_core::Source::Camera,
        Some(&capture_protocol_core::DeviceDescriptor {
            name: info.name.clone(),
            serial: info.serial.clone(),
            width: info.width,
            height: info.height,
            error: None,
        }),
        sensor_clock_us,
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

const HOT_PIXEL_EVIDENCE_CANDIDATES: usize = 4;

#[derive(Clone, Debug, PartialEq)]
struct HotPixelBaselineEvidence {
    status: NativeHotPixelStatus,
    generation: u64,
    mask_profile: PixelMaskProfile,
    detection_profile: HotPixelDetectionProfile,
    sensor_width: u32,
    sensor_height: u32,
    window_duration_us: u64,
    sampled_event_count: u64,
    median_rate_hz: f64,
    threshold_rate_hz: f64,
    candidate_count: u32,
    overflow_count: u32,
    pixel_mask: Vec<u64>,
    candidates: [HotPixelCandidate; HOT_PIXEL_EVIDENCE_CANDIDATES],
    candidate_summary_count: usize,
}

impl HotPixelBaselineEvidence {
    fn from_report(report: &NativeHotPixelReport) -> Option<Self> {
        if report.status != NativeHotPixelStatus::Completed
            || report.mask_profile.support() != PixelMaskSupport::Supported
            || report.mask_profile.validate().is_err()
            || report.detection_profile.validate().is_err()
            || report.pixel_mask.len() != report.mask_profile.word_count
        {
            return None;
        }
        let mut candidates = [HotPixelCandidate {
            x: 0,
            y: 0,
            event_count: 0,
            rate_hz: 0.0,
        }; HOT_PIXEL_EVIDENCE_CANDIDATES];
        let candidate_summary_count = report.candidates.len().min(HOT_PIXEL_EVIDENCE_CANDIDATES);
        candidates[..candidate_summary_count]
            .copy_from_slice(&report.candidates[..candidate_summary_count]);
        Some(Self {
            status: report.status,
            generation: report.generation,
            mask_profile: report.mask_profile,
            detection_profile: report.detection_profile,
            sensor_width: report.sensor_width,
            sensor_height: report.sensor_height,
            window_duration_us: report.window_duration_us,
            sampled_event_count: report.sampled_event_count,
            median_rate_hz: report.median_rate_hz,
            threshold_rate_hz: report.threshold_rate_hz,
            candidate_count: report.candidate_count,
            overflow_count: report.overflow_count,
            pixel_mask: report.pixel_mask.clone(),
            candidates,
            candidate_summary_count,
        })
    }
}

fn hot_pixel_mask_words_text(mask: &[u64]) -> String {
    mask.iter()
        .map(|word| format!("{word:016x}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn hot_pixel_candidate_summary_text(evidence: &HotPixelBaselineEvidence) -> String {
    if evidence.candidate_summary_count == 0 {
        return "none".to_owned();
    }
    evidence.candidates[..evidence.candidate_summary_count]
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            format!(
                "{},{},{},{},{:.6}",
                index + 1,
                candidate.x,
                candidate.y,
                candidate.event_count,
                candidate.rate_hz
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

#[derive(Clone, Copy)]
enum HotPixelRecordingEvidence<'a> {
    Available(&'a HotPixelBaselineEvidence),
    Unavailable(&'static str),
}

struct HotPixelEvidenceState {
    evidence: Option<HotPixelBaselineEvidence>,
    unavailable_reason: &'static str,
}

impl HotPixelEvidenceState {
    fn new() -> Self {
        Self {
            evidence: None,
            unavailable_reason: "no_completed_baseline",
        }
    }

    fn recording_evidence(&self) -> HotPixelRecordingEvidence<'_> {
        match &self.evidence {
            Some(evidence) => HotPixelRecordingEvidence::Available(evidence),
            None => HotPixelRecordingEvidence::Unavailable(self.unavailable_reason),
        }
    }

    fn record(&mut self, evidence: HotPixelBaselineEvidence) {
        self.evidence = Some(evidence);
    }

    fn invalidate(&mut self, reason: &'static str) {
        self.evidence = None;
        self.unavailable_reason = reason;
    }

    fn invalidate_for_mask_apply(&mut self) {
        self.invalidate("invalidated_by_mask_apply");
    }

    fn invalidate_for_camera_reopen(&mut self) {
        self.invalidate("invalidated_by_camera_reopen");
    }
}

fn hot_pixel_baseline_metadata(source: HotPixelRecordingEvidence<'_>) -> BTreeMap<String, String> {
    let unavailable = || "unavailable".to_owned();
    let evidence = match source {
        HotPixelRecordingEvidence::Available(evidence) => Some(evidence),
        HotPixelRecordingEvidence::Unavailable(_) => None,
    };
    let (status, missing_reason) = match source {
        HotPixelRecordingEvidence::Available(evidence) => {
            (enum_metadata_name(evidence.status), "not_applicable")
        }
        HotPixelRecordingEvidence::Unavailable(reason) => ("unavailable".to_owned(), reason),
    };
    BTreeMap::from([
        ("hot_pixel_baseline_status".to_owned(), status),
        (
            "hot_pixel_baseline_missing_reason".to_owned(),
            missing_reason.to_owned(),
        ),
        (
            "hot_pixel_baseline_generation".to_owned(),
            evidence.map_or_else(unavailable, |evidence| evidence.generation.to_string()),
        ),
        (
            "hot_pixel_baseline_sensor_width".to_owned(),
            evidence.map_or_else(unavailable, |evidence| evidence.sensor_width.to_string()),
        ),
        (
            "hot_pixel_baseline_sensor_height".to_owned(),
            evidence.map_or_else(unavailable, |evidence| evidence.sensor_height.to_string()),
        ),
        (
            "hot_pixel_baseline_window_us".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                evidence.window_duration_us.to_string()
            }),
        ),
        (
            "hot_pixel_baseline_sampled_events".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                evidence.sampled_event_count.to_string()
            }),
        ),
        (
            "hot_pixel_baseline_median_rate_hz".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                format!("{:.6}", evidence.median_rate_hz)
            }),
        ),
        (
            "hot_pixel_baseline_threshold_rate_hz".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                format!("{:.6}", evidence.threshold_rate_hz)
            }),
        ),
        (
            "hot_pixel_baseline_candidate_count".to_owned(),
            evidence.map_or_else(unavailable, |evidence| evidence.candidate_count.to_string()),
        ),
        (
            "hot_pixel_baseline_overflow_count".to_owned(),
            evidence.map_or_else(unavailable, |evidence| evidence.overflow_count.to_string()),
        ),
        (
            "hot_pixel_baseline_mask_profile".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                let mask = evidence.mask_profile;
                let index_offset = match mask.encoding {
                    PixelMaskEncoding::RowMajorCode { index_offset } => index_offset,
                    PixelMaskEncoding::PackedCoordinateList
                    | PixelMaskEncoding::Bitmap
                    | PixelMaskEncoding::Unsupported => 0,
                };
                format!(
                    "support={},width={},height={},maximum_entries={},code_bits={},word_count={},word_bits={},encoding={},index_offset={index_offset}",
                    match mask.support() {
                        PixelMaskSupport::Supported => "supported",
                        PixelMaskSupport::Unsupported => "unsupported",
                    },
                    mask.sensor_width,
                    mask.sensor_height,
                    mask.maximum_entries,
                    mask.code_bits,
                    mask.word_count,
                    mask.word_bits,
                    mask.encoding.name()
                )
            }),
        ),
        (
            "hot_pixel_baseline_detection_profile".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                let detection = evidence.detection_profile;
                format!(
                    "median_multiplier={},minimum_events={},candidate_limit={},baseline_window_us={}",
                    detection.median_multiplier,
                    detection.minimum_events,
                    detection.candidate_limit,
                    detection.baseline_window.as_micros()
                )
            }),
        ),
        (
            "hot_pixel_baseline_mask_words".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                hot_pixel_mask_words_text(&evidence.pixel_mask)
            }),
        ),
        (
            "hot_pixel_baseline_top_candidates".to_owned(),
            evidence.map_or_else(unavailable, hot_pixel_candidate_summary_text),
        ),
    ])
}

fn recording_configuration_snapshot(
    state: Option<&configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    hot_pixel: HotPixelRecordingEvidence<'_>,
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
    metadata.extend(hot_pixel_baseline_metadata(hot_pixel));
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
    path: &PathBuf,
    configuration: &NativeRecordingConfiguration,
) -> usize {
    std::mem::size_of::<NativeRecordingConfiguration>()
        .saturating_add(path.capacity())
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
    capture_protocol_core::encode_session_error(category, message)
}

fn finished_packet(total_events: u64, elapsed_seconds: f64, error: Option<&str>) -> Vec<u8> {
    capture_protocol_core::encode_session_finished(total_events, elapsed_seconds, error)
}

fn frame_packet(frame: &NativePreviewFrame, sequence: u64) -> Result<Vec<u8>, String> {
    capture_protocol_core::encode_frame_packet(&capture_protocol_core::FramePacket {
        sequence,
        width: frame.width,
        height: frame.height,
        sensor_width: frame.sensor_width,
        sensor_height: frame.sensor_height,
        sensor_clock_us: frame.sensor_clock_us,
        pixels: &frame.pixels,
    })
    .map_err(|error| {
        format!("preview produced a frame outside the capture protocol bounds: {error}")
    })
}

fn recording_error_text(recording: &RecordingStats) -> Option<String> {
    match (recording.raw.error.as_deref(), recording.error.as_deref()) {
        (Some(raw), Some(derived)) => Some(format!("{raw}; derived event MCAP: {derived}")),
        (Some(raw), None) => Some(raw.to_owned()),
        (None, Some(derived)) if recording.raw.path.is_some() => {
            Some(format!("derived event MCAP: {derived}"))
        }
        (None, Some(error)) => Some(error.to_owned()),
        (None, None) => None,
    }
}

fn recording_report(
    stats: &StreamStats,
    recording_queue_bytes: usize,
) -> capture_protocol_core::RecordingReport {
    let recording = &stats.recording;
    let raw = &recording.raw;
    let derived = &recording.derived;
    let raw_phase = match raw.state() {
        RawTrialState::Absent => wire::RawEvidencePhase::Idle,
        RawTrialState::Active => wire::RawEvidencePhase::Recording,
        RawTrialState::Complete => wire::RawEvidencePhase::Complete,
        RawTrialState::Incomplete => wire::RawEvidencePhase::Failed,
    };
    let derived_phase = derived.phase.wire_phase();
    capture_protocol_core::RecordingReport {
        phase: recording.phase(),
        path: recording.path.clone(),
        bytes_written: derived.bytes_written,
        events_written: derived.events_written,
        triggers_written: derived.triggers_written,
        queue_bytes: recording_queue_bytes
            .saturating_add(derived.queue_bytes)
            .min(u64::MAX as usize) as u64,
        finalized: recording.finalized(),
        error: recording_error_text(recording),
        outcome: recording.outcome(),
        raw_evidence: capture_protocol_core::RawEvidenceReport {
            phase: raw_phase,
            path: raw.path.clone(),
            bytes_written: raw.bytes_written,
            blocks_written: raw.blocks_written,
            blocks_admitted: raw.blocks_admitted,
            finalized: raw.finalized,
            error: raw.error.clone(),
        },
        derived_mcap: capture_protocol_core::DerivedMcapReport {
            phase: derived_phase,
            path: derived.path.clone().or_else(|| recording.path.clone()),
            events_written: derived.events_written,
            triggers_written: derived.triggers_written,
            bytes_written: derived.bytes_written,
            queue_bytes: derived.queue_bytes.min(u64::MAX as usize) as u64,
            queue_high_water_bytes: derived.high_water_bytes.min(u64::MAX as usize) as u64,
            live_failures: derived.live_failures,
            admission_failures: derived.admission_failures,
            recovery_attempts: derived.recovery_attempts,
            derivation_elapsed_ms: derived.derivation_elapsed_ms,
            finalized: derived.is_complete(),
            error: derived.error.clone(),
            piezo_samples_written: derived.piezo_samples_written,
        },
    }
}

fn diagnostics_packet(
    stats: &StreamStats,
    recording_queue_bytes: usize,
    session_generation: u64,
    diagnostic_sequence: u64,
) -> Vec<u8> {
    let display_adjustment = stats
        .preview
        .display_policy
        .zip(stats.preview.applied_settings.as_ref())
        .map(|(applied, settings)| {
            let args = applied.diagnostic_args(settings);
            capture_protocol_core::DisplayAdjustmentReport {
                applied_accumulation_ms: args.applied_accumulation_ms,
                mode: args.mode,
                preset: args.preset,
                reason: args.reason,
                provenance: args.provenance,
                observed_batches: args.observed_batches,
                median_events_per_us: args.median_events_per_us,
            }
        });
    capture_protocol_core::encode_diagnostics(&capture_protocol_core::DiagnosticsReport {
        session_generation,
        diagnostic_sequence,
        acquisition: capture_protocol_core::AcquisitionReport {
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
        recording: recording_report(stats, recording_queue_bytes),
        preview: capture_protocol_core::PreviewReport {
            sequence: stats.preview.sequence,
            fps: stats.preview.fps,
            accumulation_ms: stats.preview.accumulation_ms,
            paused: stats.preview.paused,
            skipped_batches: stats.preview.skipped_batches,
            processing_ms: stats.preview.processing_ms,
            display_adjustment,
        },
        visualization: capture_protocol_core::VisualizationReport {
            phase: stats.visualization.phase,
            sampled_events: stats.visualization.sampled_events,
            skipped_batches: stats.visualization.skipped_batches,
            queue_bytes: stats.visualization.queue_bytes.min(u64::MAX as usize) as u64,
            error: stats.visualization.error.clone(),
        },
        piezo: capture_protocol_core::PiezoReport {
            phase: stats.piezo.phase,
            port: stats.piezo.port.clone(),
            message: stats.piezo.message.clone(),
            samples_received: stats.piezo.samples_received,
        },
    })
}

fn hot_pixel_report_packet(report: &NativeHotPixelReport) -> Result<Vec<u8>, String> {
    let status = match report.status {
        NativeHotPixelStatus::Idle => wire::HotPixelBaselineStatus::Idle,
        NativeHotPixelStatus::Running => wire::HotPixelBaselineStatus::Running,
        NativeHotPixelStatus::Completed => wire::HotPixelBaselineStatus::Completed,
        NativeHotPixelStatus::Cancelled => wire::HotPixelBaselineStatus::Cancelled,
        NativeHotPixelStatus::RejectedStaleGeneration => {
            wire::HotPixelBaselineStatus::RejectedStaleGeneration
        }
        NativeHotPixelStatus::RejectedAlreadyRunning => {
            wire::HotPixelBaselineStatus::RejectedAlreadyRunning
        }
        NativeHotPixelStatus::RejectedUnknownGeneration => {
            wire::HotPixelBaselineStatus::RejectedUnknownGeneration
        }
        NativeHotPixelStatus::RejectedNotIdle => wire::HotPixelBaselineStatus::RejectedNotIdle,
        NativeHotPixelStatus::RejectedGeometry => wire::HotPixelBaselineStatus::RejectedGeometry,
    };
    let candidates = report
        .candidates
        .iter()
        .map(|candidate| capture_protocol_core::HotPixelCandidateReport {
            x: candidate.x,
            y: candidate.y,
            event_count: candidate.event_count,
            rate_hz: candidate.rate_hz,
        })
        .collect();
    let profile = if report.mask_profile.support() == PixelMaskSupport::Supported {
        capture_protocol_core::HotPixelProfileState::Active(HotPixelProfile {
            mask: report.mask_profile,
            detection: report.detection_profile,
        })
    } else {
        capture_protocol_core::HotPixelProfileState::Unsupported {
            mask: report.mask_profile,
            detection: report.detection_profile,
        }
    };
    capture_protocol_core::encode_hot_pixel_baseline_report(
        &capture_protocol_core::HotPixelBaselineReport {
            status,
            generation: report.generation,
            sensor_width: report.sensor_width,
            sensor_height: report.sensor_height,
            start_sensor_time_us: report.start_sensor_time_us,
            end_sensor_time_us: report.end_sensor_time_us,
            window_duration_us: report.window_duration_us,
            sampled_event_count: report.sampled_event_count,
            median_rate_hz: report.median_rate_hz,
            threshold_rate_hz: report.threshold_rate_hz,
            candidate_count: report.candidate_count,
            overflow_count: report.overflow_count,
            candidates,
            profile,
            pixel_mask: report.pixel_mask.clone(),
        },
    )
    .map_err(|error| format!("could not encode the hot-pixel baseline report: {error}"))
}

fn publish_hot_pixel_cancellation(
    detector: &mut Option<HotPixelDetector>,
    bus: &OutputBus,
) -> Result<Option<u64>, String> {
    let Some(detector) = detector.as_mut() else {
        return Ok(None);
    };
    let Some(report) = detector.cancel() else {
        return Ok(None);
    };
    let generation = report.generation;
    bus.publish_critical(hot_pixel_report_packet(&report)?)?;
    Ok(Some(generation))
}

fn rejected_hot_pixel_report(
    profile: capture_protocol_core::HotPixelProfileState,
    generation: u64,
    width: u32,
    height: u32,
    status: NativeHotPixelStatus,
) -> Option<NativeHotPixelReport> {
    let (mask_profile, detection_profile, word_count) = match profile {
        capture_protocol_core::HotPixelProfileState::Active(profile) => {
            (profile.mask, profile.detection, profile.mask.word_count)
        }
        capture_protocol_core::HotPixelProfileState::Unsupported { mask, detection } => {
            (mask, detection, 0)
        }
        capture_protocol_core::HotPixelProfileState::Legacy => return None,
    };
    Some(NativeHotPixelReport {
        status,
        generation,
        mask_profile,
        detection_profile,
        sensor_width: width,
        sensor_height: height,
        start_sensor_time_us: 0,
        end_sensor_time_us: 0,
        window_duration_us: 0,
        sampled_event_count: 0,
        median_rate_hz: 0.0,
        threshold_rate_hz: 0.0,
        candidate_count: 0,
        overflow_count: 0,
        candidates: Vec::new(),
        pixel_mask: vec![0; word_count],
    })
}

fn write_output_packet(
    fd: libc::c_int,
    packet: &[u8],
    bus: &OutputBus,
    timeout: Duration,
) -> io::Result<()> {
    let initial_deadline = Instant::now() + timeout;
    let mut offset = 0;
    while offset < packet.len() {
        let remaining = bus
            .write_deadline(initial_deadline)
            .saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "native protocol output stalled",
            ));
        }
        let written =
            unsafe { libc::write(fd, packet[offset..].as_ptr().cast(), packet.len() - offset) };
        if written > 0 {
            offset += written as usize;
            continue;
        }
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "native protocol output wrote no bytes",
            ));
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if error.kind() != io::ErrorKind::WouldBlock {
            return Err(error);
        }
        let mut descriptor = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        let timeout_ms = remaining.as_millis().clamp(1, 100) as i32;
        if unsafe { libc::poll(&mut descriptor, 1, timeout_ms) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
    Ok(())
}

fn output_writer(
    bus: Arc<OutputBus>,
    stats: Arc<Mutex<StreamStats>>,
    recorder_queue: Arc<RecorderQueue>,
) -> thread::JoinHandle<io::Result<()>> {
    thread::spawn(move || {
        let result = (|| {
            unix_lifecycle::set_nonblocking(libc::STDOUT_FILENO)?;
            while let Some(item) = bus.wait_next() {
                let packet = match item {
                    OutputItem::Packet(packet) => packet,
                    OutputItem::Diagnostics(ticket) => {
                        let packet = {
                            let snapshot = stats
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            let (generation, sequence) = bus.next_diagnostic_tag();
                            diagnostics_packet(
                                &snapshot,
                                recorder_queue.pending_bytes(),
                                generation,
                                sequence,
                            )
                        };
                        bus.complete_diagnostics(ticket);
                        packet
                    }
                };
                if packet.len() < 8
                    || packet.len() > MAX_ENVELOPE_BYTES + std::mem::size_of::<u32>()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "worker attempted to write an invalid protocol packet size",
                    ));
                }
                write_output_packet(libc::STDOUT_FILENO, &packet, &bus, OUTPUT_STALL_TIMEOUT)?;
            }
            Ok(())
        })();
        if let Err(error) = &result {
            bus.output_failed(format!("native protocol output failed: {error}"));
        }
        result
    })
}

fn decode_control(packet: &[u8]) -> Result<WorkerCommand, String> {
    if packet.len() < 8 || packet.len() > MAX_ENVELOPE_BYTES + std::mem::size_of::<u32>() {
        return Err("control packet length is outside the version 1 bounds".into());
    }
    if !flatbuffers::buffer_has_identifier(packet, "PCAP", true) {
        return Err("control packet identifier is not PCAP".into());
    }
    let envelope = capture_protocol_core::decode_envelope(packet)
        .map_err(|error| format!("invalid control packet: {error}"))?;
    if envelope.payload_type() == wire::Payload::ConfigurationState {
        return configuration::decode_configuration_state_request(packet)
            .map(WorkerCommand::Configure)
            .map_err(|error| format!("invalid camera configuration request: {error:?}"));
    }
    if envelope.payload_type() == wire::Payload::CameraReconnectRequest {
        return configuration::decode_camera_reconnect_request(packet)
            .map(WorkerCommand::Reconnect)
            .map_err(|error| format!("invalid camera reconnect request: {error:?}"));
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
    let context = match recording_context::command_context(command) {
        Ok(context) => context,
        Err(error) => return Ok(WorkerCommand::Unsupported(error)),
    };
    if path.len() > MAX_CONTROL_PATH_BYTES {
        return Ok(WorkerCommand::Unsupported(format!(
            "recording path exceeds {MAX_CONTROL_PATH_BYTES} bytes"
        )));
    }
    match command.kind() {
        wire::CommandKind::StartRecording if !path.is_empty() => Ok(WorkerCommand::StartRecording(
            PathBuf::from(path),
            command.accumulation_ms(),
            context,
        )),
        wire::CommandKind::StartRecording => Ok(WorkerCommand::Unsupported(
            "recording start requires a destination path".into(),
        )),
        wire::CommandKind::StopRecording => Ok(WorkerCommand::StopRecording),
        wire::CommandKind::PausePreview => Ok(WorkerCommand::PausePreview),
        wire::CommandKind::ResumePreview => Ok(WorkerCommand::ResumePreview),
        wire::CommandKind::Shutdown => Ok(WorkerCommand::Shutdown),
        wire::CommandKind::EnableRerun if path.is_empty() => Ok(WorkerCommand::EnableRerun),
        wire::CommandKind::EnableRerun => Ok(WorkerCommand::Unsupported(
            "Rerun stream start is view-only and must not carry a recording path".into(),
        )),
        wire::CommandKind::DisableRerun => Ok(WorkerCommand::DisableRerun),
        wire::CommandKind::StartHotPixelBaseline if command.baseline_generation() > 0 => Ok(
            WorkerCommand::StartHotPixelBaseline(command.baseline_generation()),
        ),
        wire::CommandKind::StartHotPixelBaseline => Ok(WorkerCommand::Unsupported(
            "hot-pixel baseline start requires a nonzero generation".into(),
        )),
        wire::CommandKind::StopHotPixelBaseline if command.baseline_generation() > 0 => Ok(
            WorkerCommand::StopHotPixelBaseline(command.baseline_generation()),
        ),
        wire::CommandKind::StopHotPixelBaseline => Ok(WorkerCommand::Unsupported(
            "hot-pixel baseline stop requires a nonzero generation".into(),
        )),
        other => Ok(WorkerCommand::Unsupported(format!(
            "unknown native control command {other:?}"
        ))),
    }
}

fn start_control_reader(
    sender: SyncSender<WorkerCommand>,
    cancel: impl Fn() + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let stdin = io::stdin();
        let mut input = stdin.lock();
        loop {
            let command = match read_packet(&mut input) {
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

fn transport_summary_text(
    telemetry: &NativeTransportTelemetry,
    budget: NativeTransportBudget,
) -> String {
    format!(
        "raw_bytes_received={} raw_bytes_admitted={} raw_bytes_written={} raw_blocks_received={} raw_blocks_admitted={} raw_blocks_written={} transport_overflow_count={} backlog_high_water_blocks={} oldest_queued_block_age_high_water_us={} decoded_batch_wait_total_us={} decoded_batch_wait_high_water_us={} decoded_batches_dropped={} decoded_events_dropped={} decoded_batch_high_water_batches={} transport_budget_bytes={} ring_slots={} transfer_queue_depth={}",
        telemetry.raw_bytes_received,
        telemetry.raw_bytes_admitted,
        telemetry.raw_bytes_written,
        telemetry.raw_blocks_received,
        telemetry.raw_blocks_admitted,
        telemetry.raw_blocks_written,
        telemetry.transport_overflow_count,
        telemetry.backlog_high_water_blocks,
        telemetry.oldest_queued_block_age_high_water_us,
        telemetry.decoded_batch_wait_total_us,
        telemetry.decoded_batch_wait_high_water_us,
        telemetry.decoded_batches_dropped,
        telemetry.decoded_events_dropped,
        telemetry.decoded_batch_high_water_batches,
        budget.transport_bytes(),
        budget.ring_slots,
        budget.transfer_queue_depth,
    )
}

fn recording_summary_text(recording: &RecordingStats) -> String {
    let raw_state = match recording.raw.state() {
        RawTrialState::Absent => "absent",
        RawTrialState::Active => "active",
        RawTrialState::Complete => "complete",
        RawTrialState::Incomplete => "incomplete",
    };
    let derived_state = recording.derived.phase.summary_label();
    format!(
        "phase={:?} outcome={:?} finalized={} path={:?} raw_state={raw_state} raw_path={:?} raw_bytes={} raw_blocks_written={} raw_blocks_admitted={} raw_finalized={} raw_error={:?} mcap_state={derived_state} mcap_path={:?} mcap_events={} mcap_triggers={} mcap_bytes={} mcap_queue_bytes={} mcap_queue_high_water_bytes={} mcap_live_failures={} mcap_admission_failures={} mcap_recovery_attempts={} mcap_derivation_ms={} mcap_error={:?}",
        recording.phase(),
        recording.outcome(),
        recording.finalized(),
        recording.path,
        recording.raw.path,
        recording.raw.bytes_written,
        recording.raw.blocks_written,
        recording.raw.blocks_admitted,
        recording.raw.finalized,
        recording.raw.error,
        recording.derived.path,
        recording.derived.events_written,
        recording.derived.triggers_written,
        recording.derived.bytes_written,
        recording.derived.queue_bytes,
        recording.derived.high_water_bytes,
        recording.derived.live_failures,
        recording.derived.admission_failures,
        recording.derived.recovery_attempts,
        recording.derived.derivation_elapsed_ms,
        recording.derived.error,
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
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
    update: impl FnOnce(&mut RecordingStats),
) {
    let critical = {
        let mut stats = stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let prior = stats.recording.clone();
        update(&mut stats.recording);
        let recording = &stats.recording;
        prior.lifecycle != recording.lifecycle
            || prior.error != recording.error
            || prior.path != recording.path
            || prior.raw.finalized != recording.raw.finalized
            || prior.raw.outcome != recording.raw.outcome
            || prior.raw.error != recording.raw.error
            || prior.raw.path != recording.raw.path
            || prior.derived.phase != recording.derived.phase
            || prior.derived.error != recording.derived.error
            || prior.derived.path != recording.derived.path
    };
    if critical {
        bus.force_diagnostics();
    } else {
        bus.request_diagnostics();
    }
}

fn copy_recording_progress(recording: &mut RecordingStats, snapshot: &NativeRecordingStats) {
    recording.derived.live_progress(snapshot);
    recording.project_lifecycle();
}

fn raw_evidence_path(recording_path: &Path) -> Result<PathBuf, String> {
    if recording_path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("evt3"))
    {
        return Err(
            "the recording destination already uses the raw EVT3 evidence extension; choose an MCAP destination"
                .into(),
        );
    }
    let raw_path = recording_path.with_extension("evt3");
    if raw_path == recording_path {
        return Err("the raw EVT3 evidence path collides with the recording destination".into());
    }
    Ok(raw_path)
}

fn raw_destination_available(raw_path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(raw_path) {
        Ok(_) => Err(format!(
            "raw EVT3 evidence already exists and will not be overwritten: {}",
            raw_path.display()
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "could not inspect the raw EVT3 evidence destination {}: {error}",
            raw_path.display()
        )),
    }
}

fn recording_destination_available(recording_path: &Path) -> Result<(), String> {
    if !recording_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
    {
        return Err("the recording destination must use the .mcap extension".into());
    }
    match std::fs::symlink_metadata(recording_path) {
        Ok(_) => Err(format!(
            "recording destination already exists and will not be overwritten: {}",
            recording_path.display()
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "could not inspect the recording destination {}: {error}",
            recording_path.display()
        )),
    }
}

fn unix_time_ns() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_nanos()).ok())
        .filter(|timestamp| *timestamp != 0)
        .ok_or_else(|| {
            "system clock is before the UNIX epoch; raw evidence timestamps are unavailable"
                .to_owned()
        })
}

fn raw_session_id(raw_path: &Path, created_unix_ns: u64, info: &NativeDeviceInfo) -> [u8; 16] {
    static RAW_SESSION_SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let sequence = RAW_SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut digest = Sha256::new();
    digest.update(b"prophesee-capture-raw-evt3-session-v1");
    digest.update(info.name.as_bytes());
    digest.update([0]);
    digest.update(info.serial.as_bytes());
    digest.update([0]);
    digest.update(raw_path.as_os_str().as_encoded_bytes());
    digest.update(created_unix_ns.to_le_bytes());
    digest.update(std::process::id().to_le_bytes());
    digest.update(sequence.to_le_bytes());
    let digest = digest.finalize();
    let mut session = [0_u8; 16];
    session.copy_from_slice(&digest[..16]);
    if session == [0_u8; 16] {
        session[0] = 1;
    }
    session
}

fn raw_source_model(model: &CameraModelId) -> SourceModel {
    match model.as_str() {
        "prophesee_evk4" => SourceModel::PropheseeEvk4,
        "prophesee_evk3_hd" => SourceModel::PropheseeEvk3Hd,
        _ => SourceModel::Unknown,
    }
}

fn raw_manifest_entries(
    configuration: &NativeRecordingConfiguration,
) -> Result<Vec<ManifestEntry>, String> {
    let mut entries = Vec::with_capacity(configuration.metadata.len());
    for (key, value) in &configuration.metadata {
        let value = if value.is_empty() {
            if key.starts_with(native_stream_types::recording_context::CONTEXT_METADATA_PREFIX) {
                native_raw_evt3::EMPTY_MANIFEST_VALUE.to_owned()
            } else {
                continue;
            }
        } else {
            value.clone()
        };
        if value.len() > 4096 {
            return Err(format!(
                "recording configuration metadata {key:?} exceeds the raw EVT3 manifest value bound"
            ));
        }
        entries.push(ManifestEntry::new(key.clone(), value));
    }
    Ok(entries)
}

fn raw_attachments(
    configuration: &NativeRecordingConfiguration,
) -> Result<Vec<RawEvt3Attachment>, String> {
    let mut attachments = Vec::with_capacity(configuration.attachments.len());
    for (name, _media_type, payload) in &configuration.attachments {
        let kind = match name.as_str() {
            "configuration-state.pcapmsg" => AttachmentKind::ConfigurationState,
            "device-capabilities.pcapmsg" => AttachmentKind::DeviceCapabilities,
            other => {
                return Err(format!(
                    "recording configuration attachment {other:?} has no raw EVT3 evidence kind"
                ));
            }
        };
        attachments.push(RawEvt3Attachment::new(kind, name.clone(), payload.clone()));
    }
    Ok(attachments)
}

struct RawEvidenceInput<'a> {
    recording_path: &'a Path,
    info: &'a NativeDeviceInfo,
    model: &'a CameraModelId,
    configuration: &'a NativeRecordingConfiguration,
    sensor_clock_start: Option<SensorClockStartMicros>,
}

fn raw_evt3_spec(input: RawEvidenceInput<'_>) -> Result<(PathBuf, RawEvt3Spec), String> {
    let raw_path = raw_evidence_path(input.recording_path)?;
    let created_unix_ns = unix_time_ns()?;
    let source = SourceIdentity::new(
        SourceKind::Camera,
        raw_source_model(input.model),
        input.info.name.clone(),
        input.info.serial.clone(),
    )
    .map_err(|error| error.to_string())?;
    let geometry = SensorGeometry::new(input.info.width, input.info.height)
        .map_err(|error| error.to_string())?;
    let spec = RawEvt3Spec::new(
        source,
        geometry,
        created_unix_ns,
        raw_session_id(&raw_path, created_unix_ns, input.info),
    )
    .with_sensor_clock_start(input.sensor_clock_start)
    .with_manifest_entries(raw_manifest_entries(input.configuration)?)
    .with_attachments(raw_attachments(input.configuration)?);
    Ok((raw_path, spec))
}

fn native_raw_admission_failure(error: AdmissionError) -> NativeRawAdmissionFailure {
    match error {
        AdmissionError::Closed => NativeRawAdmissionFailure::failure(
            "raw EVT3 writer is no longer accepting driver blocks",
        ),
        AdmissionError::Incomplete(reason) => match reason {
            IncompleteReason::PoolExhausted { slots } => NativeRawAdmissionFailure::overflow(
                format!("raw EVT3 block pool with {slots} slots was exhausted"),
            ),
            reason => NativeRawAdmissionFailure::failure(format!(
                "raw EVT3 driver block admission failed: {reason}"
            )),
        },
    }
}

fn native_raw_admission_message(failure: &NativeRawAdmissionFailure) -> String {
    match failure.kind() {
        NativeRawAdmissionFailureKind::Overflow => {
            format!("raw EVT3 admission overflow: {}", failure.message())
        }
        NativeRawAdmissionFailureKind::Failure => {
            format!("raw EVT3 admission failure: {}", failure.message())
        }
    }
}

struct RawEvt3BlockSink {
    writer: Arc<Mutex<Option<RawEvt3Writer>>>,
}

impl NativeRawBlockSink for RawEvt3BlockSink {
    fn try_admit_block(
        &self,
        receipt: NativeRawBlockReceipt,
        bytes: &[u8],
    ) -> Result<(), NativeRawAdmissionFailure> {
        let writer = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(writer) = writer.as_ref() else {
            return Err(NativeRawAdmissionFailure::failure(
                "raw EVT3 writer is closed",
            ));
        };
        writer
            .admit_block(
                HostReceipt {
                    unix_ns: receipt.unix_ns,
                    monotonic_ns: receipt.monotonic_ns,
                },
                bytes,
            )
            .map(|_| ())
            .map_err(native_raw_admission_failure)
    }
}

struct RawRecordingSession {
    path: PathBuf,
    writer: Arc<Mutex<Option<RawEvt3Writer>>>,
}

impl RawRecordingSession {
    fn create(input: RawEvidenceInput<'_>) -> Result<Self, String> {
        let (raw_path, spec) = raw_evt3_spec(input)?;
        raw_destination_available(&raw_path)?;
        let writer = RawEvt3Writer::create(&raw_path, spec, RawEvt3PoolConfig::default())
            .map_err(|error| error.to_string())?;
        Ok(Self {
            path: raw_path,
            writer: Arc::new(Mutex::new(Some(writer))),
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn sink(&self) -> Arc<dyn NativeRawBlockSink> {
        Arc::new(RawEvt3BlockSink {
            writer: Arc::clone(&self.writer),
        })
    }

    fn stop(
        self,
        detach_sink: impl FnOnce() -> bool,
        evidence: impl FnOnce() -> (NativeRawSinkTelemetry, Option<NativeRawAdmissionFailure>),
        abort_reason: Option<String>,
    ) -> RawRecordingStop {
        let sink_detached = detach_sink();
        let (telemetry, admission_failure) = evidence();
        let writer = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        RawRecordingStop {
            path: self.path,
            sink_detached,
            telemetry,
            admission_failure,
            abort_reason,
            writer,
        }
    }
}

struct RawRecordingStop {
    path: PathBuf,
    sink_detached: bool,
    telemetry: NativeRawSinkTelemetry,
    admission_failure: Option<NativeRawAdmissionFailure>,
    abort_reason: Option<String>,
    writer: Option<RawEvt3Writer>,
}

struct RawStopReport {
    path: PathBuf,
    sink_detached: bool,
    telemetry: NativeRawSinkTelemetry,
    admission_failure: Option<NativeRawAdmissionFailure>,
    abort_reason: Option<String>,
    receipt: Option<RawEvt3Receipt>,
}

impl RawRecordingStop {
    fn finish(self) -> RawStopReport {
        let admission_failure = self.admission_failure;
        let abort_reason = self.abort_reason;
        let cancel = admission_failure.is_some() || abort_reason.is_some();
        let receipt = self.writer.map(|writer| {
            if cancel {
                writer.cancel();
            }
            writer.finish()
        });
        RawStopReport {
            path: self.path,
            sink_detached: self.sink_detached,
            telemetry: self.telemetry,
            admission_failure,
            abort_reason,
            receipt,
        }
    }
}

fn raw_incomplete_message(
    abort_reason: Option<&str>,
    reason: Option<&IncompleteReason>,
    failure: Option<&NativeRawAdmissionFailure>,
) -> String {
    let mut message = abort_reason
        .map(str::to_owned)
        .unwrap_or_else(|| "raw EVT3 evidence is incomplete".to_owned());
    if let Some(reason) = reason {
        message.push_str(&format!("; {reason}"));
    }
    if let Some(failure) = failure {
        message.push_str("; ");
        message.push_str(&native_raw_admission_message(failure));
    }
    message
}

fn apply_raw_stop(
    report: &RawStopReport,
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
) -> Option<String> {
    let mut failure = None;
    {
        let mut stats = stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let recording = &mut stats.recording;
        recording.raw.path = Some(report.path.to_string_lossy().into_owned());
        recording.raw.blocks_admitted = report.telemetry.raw_blocks_admitted;
        let reason = match &report.receipt {
            Some(receipt) => {
                recording.raw.bytes_written = receipt.file_bytes_written;
                recording.raw.blocks_written = receipt.blocks_written;
                match &receipt.outcome {
                    RawEvt3Outcome::Complete(_) => None,
                    RawEvt3Outcome::Incomplete(reason) => Some(reason.clone()),
                }
            }
            None => Some(IncompleteReason::SinkFailure {
                operation: "finalize".to_owned(),
                message: "raw EVT3 writer handle was unavailable".to_owned(),
            }),
        };
        let sink_lost = !report.sink_detached;
        if reason.is_none() && report.admission_failure.is_none() && !sink_lost {
            recording.raw.finalized = true;
            recording.raw.outcome = wire::RecordingOutcome::Completed;
            recording.raw.error = None;
            recording.project_lifecycle();
        } else {
            let sink_reason = IncompleteReason::SinkFailure {
                operation: "detach_sink".to_owned(),
                message: "raw EVT3 block sink was not installed when recording stopped".to_owned(),
            };
            let message = raw_incomplete_message(
                report.abort_reason.as_deref(),
                reason.as_ref().or(sink_lost.then_some(&sink_reason)),
                report.admission_failure.as_ref(),
            );
            recording.raw.finalized = false;
            recording.raw.outcome = if report.admission_failure.is_none()
                && matches!(reason, Some(IncompleteReason::Cancelled))
            {
                wire::RecordingOutcome::AbortedIncomplete
            } else {
                wire::RecordingOutcome::FailedIncomplete
            };
            recording.raw.error = Some(message.clone());
            recording.project_lifecycle();
            failure = Some(message);
        }
    }
    bus.force_diagnostics();
    failure
}

fn request_derived_recording_stop(
    raw_failure: Option<&str>,
    queue: &RecorderQueue,
    bus: &OutputBus,
) {
    let request = match raw_failure {
        Some(message) => RecorderInput::Abort(message.to_owned()),
        None => RecorderInput::Stop,
    };
    if let Err(error) = queue.push_control(request) {
        publish_error(
            bus,
            "recording_derived_stop",
            &format!(
                "could not stop the derived event MCAP after raw evidence finalization: {error}"
            ),
        );
    }
}

fn finish_raw_recording(
    stop: RawRecordingStop,
    stats: &Arc<Mutex<StreamStats>>,
    queue: &Arc<RecorderQueue>,
    bus: &Arc<OutputBus>,
) {
    let report = stop.finish();
    let failure = apply_raw_stop(&report, stats, bus);
    request_derived_recording_stop(failure.as_deref(), queue, bus);
}

fn stop_raw_recording(
    camera: &NativeCamera,
    session: RawRecordingSession,
    abort_reason: Option<String>,
) -> RawRecordingStop {
    session.stop(
        || camera.remove_raw_block_sink().is_some(),
        || (camera.raw_sink_telemetry(), camera.raw_admission_failure()),
        abort_reason,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RecordingFinish {
    Continuing {
        derived_error: Option<String>,
    },
    Finalized {
        derived_error: Option<String>,
    },
    Rejected {
        outcome: wire::RecordingOutcome,
        message: String,
    },
    Incomplete {
        outcome: wire::RecordingOutcome,
        message: String,
        derived_error: Option<String>,
    },
}

impl RecordingFinish {
    fn derived_failure(&self) -> bool {
        match self {
            Self::Continuing { derived_error } | Self::Finalized { derived_error } => {
                derived_error.is_some()
            }
            Self::Rejected { .. } | Self::Incomplete { .. } => false,
        }
    }

    fn failure_report(&self) -> Option<&str> {
        match self {
            Self::Rejected { message, .. } | Self::Incomplete { message, .. } => Some(message),
            Self::Continuing { .. } | Self::Finalized { .. } => None,
        }
    }

    fn apply(&self, recording: &mut RecordingStats) {
        match self {
            Self::Continuing { derived_error } => {
                if let Some(error) = derived_error {
                    recording.derived.live_unavailable(error.clone());
                }
            }
            Self::Finalized { derived_error } => {
                match derived_error {
                    Some(error) => recording.derived.live_unavailable(error.clone()),
                    None => {
                        recording.derived.phase = DerivedMcapPhase::Complete;
                        recording.derived.error = None;
                    }
                }
                recording.error = derived_error.clone();
            }
            Self::Rejected { outcome, message } => {
                recording.derived.phase = DerivedMcapPhase::Failed { outcome: *outcome };
                recording.error = Some(message.clone());
            }
            Self::Incomplete {
                outcome,
                derived_error,
                ..
            } => {
                recording.raw.outcome = *outcome;
                if let Some(error) = derived_error {
                    recording.derived.live_unavailable(error.clone());
                }
                recording.error = derived_error.clone();
            }
        }
        recording.project_lifecycle();
    }
}

fn recording_finish(
    raw: RawTrialState,
    raw_outcome: wire::RecordingOutcome,
    raw_error: Option<&str>,
    prior_error: Option<&str>,
    finalize_error: Option<&str>,
) -> RecordingFinish {
    let derived_error = match (prior_error, finalize_error) {
        (Some(prior), Some(finalize)) if prior == finalize => Some(prior.to_owned()),
        (Some(prior), Some(finalize)) => Some(format!("{prior}; {finalize}")),
        (Some(error), None) | (None, Some(error)) => Some(error.to_owned()),
        (None, None) => None,
    };
    match raw {
        RawTrialState::Absent => match derived_error {
            Some(message) => RecordingFinish::Rejected {
                outcome: wire::RecordingOutcome::FailedIncomplete,
                message,
            },
            None => RecordingFinish::Finalized {
                derived_error: None,
            },
        },
        RawTrialState::Active => RecordingFinish::Continuing { derived_error },
        RawTrialState::Complete => RecordingFinish::Finalized { derived_error },
        RawTrialState::Incomplete => {
            let raw_message = raw_error.map_or_else(
                || "raw EVT3 evidence is incomplete".to_owned(),
                str::to_owned,
            );
            let derived_error = derived_error.filter(|error| Some(error.as_str()) != raw_error);
            let message = match &derived_error {
                Some(derived) => format!("{raw_message}; derived event MCAP: {derived}"),
                None => raw_message,
            };
            let outcome = match raw_outcome {
                wire::RecordingOutcome::AbortedIncomplete => {
                    wire::RecordingOutcome::AbortedIncomplete
                }
                _ => wire::RecordingOutcome::FailedIncomplete,
            };
            RecordingFinish::Incomplete {
                outcome,
                message,
                derived_error,
            }
        }
    }
}

fn raw_trial_snapshot(
    stats: &Arc<Mutex<StreamStats>>,
) -> (RawTrialState, wire::RecordingOutcome, Option<String>) {
    let stats = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (
        stats.recording.raw.state(),
        stats.recording.raw.outcome,
        stats.recording.raw.error.clone(),
    )
}

fn recover_derived_mcap(
    stats: &Arc<Mutex<StreamStats>>,
    bus: &Arc<OutputBus>,
) -> Result<prophesee_events::raw_evt3::RawDerivationReport, String> {
    let (mcap_path, raw_path) = {
        let stats = stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let recording = &stats.recording;
        if recording.raw.state() != RawTrialState::Complete {
            return Err("derived event MCAP recovery requires complete raw EVT3 evidence".into());
        }
        let mcap_path = recording
            .path
            .clone()
            .ok_or_else(|| "the recording destination is unavailable".to_owned())?;
        let raw_path = recording
            .raw
            .path
            .clone()
            .ok_or_else(|| "the raw EVT3 evidence path is unavailable".to_owned())?;
        (PathBuf::from(mcap_path), PathBuf::from(raw_path))
    };
    update_recording_stats(stats, bus, |recording| {
        recording.error = None;
        recording.derived.begin_derivation();
        recording.project_lifecycle();
    });
    if !mcap_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
    {
        return Err("derived event MCAP recovery requires an .mcap destination".into());
    }
    if raw_evidence_path(&mcap_path).ok().as_deref() != Some(raw_path.as_path()) {
        return Err("the raw EVT3 evidence path does not match the recording destination".into());
    }
    discard_incomplete_output(&mcap_path)
        .map_err(|error| format!("cannot discard the incomplete derived MCAP: {error}"))?;
    let sidecar = checkpoint_sidecar_path(&mcap_path);
    match std::fs::remove_file(&sidecar) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "cannot discard the derived MCAP checkpoint sidecar {}: {error}",
                sidecar.display()
            ));
        }
    }
    let derivation_started = Instant::now();
    let report = derive_raw_evt3_container(&raw_path, &mcap_path, &DerivationOptions::default())
        .map_err(|error| format!("cannot derive the event MCAP from raw EVT3 evidence: {error}"))?;
    let elapsed_ms = u64::try_from(derivation_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    update_recording_stats(stats, bus, |recording| {
        recording.derived.derivation_elapsed_ms = elapsed_ms;
    });
    Ok(report)
}

fn complete_derived_recovery(stats: &Arc<Mutex<StreamStats>>, bus: &Arc<OutputBus>) {
    if stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .recording
        .derived
        .is_complete()
    {
        return;
    }
    match recover_derived_mcap(stats, bus) {
        Ok(report) => {
            update_recording_stats(stats, bus, |recording| {
                recording.derived.derivation_complete(&report);
                recording.error = None;
                recording.project_lifecycle();
            });
        }
        Err(error) => {
            let raw_path = stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .recording
                .raw
                .path
                .clone()
                .unwrap_or_else(|| "the raw EVT3 evidence path".into());
            let warning = format!(
                "Raw EVT3 evidence is complete at {raw_path}. Derived event MCAP unavailable: {error}"
            );
            update_recording_stats(stats, bus, |recording| {
                recording.derived.derivation_failed(error);
                recording.error = Some(warning.clone());
                recording.project_lifecycle();
            });
        }
    }
    bus.force_diagnostics();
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
    let (raw_state, raw_outcome, raw_error) = raw_trial_snapshot(stats);
    let mark_incomplete = match raw_state {
        RawTrialState::Absent => prior_error.clone(),
        RawTrialState::Active | RawTrialState::Complete => prior_error
            .as_ref()
            .map(|error| format!("derived event MCAP incomplete: {error}")),
        RawTrialState::Incomplete => raw_error.clone().or_else(|| prior_error.clone()),
    };
    if let Some(reason) = mark_incomplete {
        active.mark_incomplete(reason);
    }
    if raw_state == RawTrialState::Absent {
        update_recording_stats(stats, bus, |recording| {
            recording.derived.phase = if prior_error.is_some() {
                DerivedMcapPhase::Failed {
                    outcome: wire::RecordingOutcome::FailedIncomplete,
                }
            } else {
                DerivedMcapPhase::Finalizing
            };
            if let Some(error) = &prior_error {
                recording.error = Some(error.clone());
            }
            recording.project_lifecycle();
        });
    }
    let finalization = active.finalize();
    queue.release_recording_start();
    let final_stats = finalization.stats;
    let finalize_error = finalization.result.err().map(|error| error.to_string());
    let finish = recording_finish(
        raw_state,
        raw_outcome,
        raw_error.as_deref(),
        prior_error.as_deref(),
        finalize_error.as_deref(),
    );
    let recovering = raw_state == RawTrialState::Complete && finish.derived_failure();
    update_recording_stats(stats, bus, |recording| {
        recording.derived.live_progress(&final_stats);
        if !recovering {
            finish.apply(recording);
        }
        recording.project_lifecycle();
    });
    if let Some(message) = finish.failure_report() {
        let (message, report) = queue.latch_failure(message.to_owned());
        if report {
            let _ = bus.publish_recording_failure("recording_finish", &message);
        }
    }
    if finish.derived_failure() {
        if raw_state == RawTrialState::Complete {
            complete_derived_recovery(stats, bus);
        } else {
            bus.force_diagnostics();
        }
    }
}

fn recording_raw_state(stats: &Arc<Mutex<StreamStats>>) -> RawTrialState {
    stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .recording
        .raw
        .state()
}

fn recorder_worker(
    info: NativeDeviceInfo,
    queue: Arc<RecorderQueue>,
    stats: Arc<Mutex<StreamStats>>,
    bus: Arc<OutputBus>,
) {
    let mut recorder: Option<NativeRecorder> = None;
    let mut derived_suspended = false;
    while let Some(item) = queue.wait_pop() {
        match item {
            RecorderItem::WriterStatus => {
                let Some(active) = recorder.as_ref() else {
                    continue;
                };
                let snapshot = active.stats();
                if snapshot.phase == NativeRecordingPhase::Failed {
                    let message = snapshot
                        .error
                        .clone()
                        .unwrap_or_else(|| "native MCAP writer failed".into());
                    update_recording_stats(&stats, &bus, |recording| {
                        copy_recording_progress(recording, &snapshot);
                    });
                    let raw_active = matches!(
                        recording_raw_state(&stats),
                        RawTrialState::Active | RawTrialState::Complete
                    );
                    if raw_active {
                        derived_suspended = true;
                        update_recording_stats(&stats, &bus, |recording| {
                            recording.derived.live_unavailable(message);
                            recording.project_lifecycle();
                        });
                    } else {
                        finish_recording(&mut recorder, &stats, &queue, &bus, Some(message));
                    }
                } else {
                    update_recording_stats(&stats, &bus, |recording| {
                        copy_recording_progress(recording, &snapshot);
                    });
                }
            }
            RecorderItem::Input(RecorderInput::Start(path, configuration)) => {
                derived_suspended = false;
                if queue.admission_failure().is_some()
                    && stats
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .recording
                        .phase()
                        == wire::RecordingPhase::Failed
                {
                    drop(configuration);
                    drop(path);
                    queue.complete_start_operation(false);
                    continue;
                }
                let raw_active = matches!(
                    recording_raw_state(&stats),
                    RawTrialState::Active | RawTrialState::Complete
                );
                update_recording_stats(&stats, &bus, |recording| {
                    recording.path = Some(path.to_string_lossy().into_owned());
                    recording.derived = DerivedMcapStats {
                        phase: if raw_active {
                            DerivedMcapPhase::Live
                        } else {
                            DerivedMcapPhase::Starting
                        },
                        path: Some(path.to_string_lossy().into_owned()),
                        ..DerivedMcapStats::default()
                    };
                    recording.error = None;
                    recording.project_lifecycle();
                });
                let status_queue = Arc::clone(&queue);
                let external_reserve = queue.external_reserve_bytes(&info);
                match NativeRecorder::start_with_notifications(
                    &path,
                    &info,
                    Some(&configuration),
                    external_reserve,
                    Arc::new(move || status_queue.notify_writer_status()),
                ) {
                    Ok(active) => {
                        recorder = Some(active);
                        update_recording_stats(&stats, &bus, |recording| {
                            if recording.derived.phase == DerivedMcapPhase::Starting {
                                recording.derived.phase = DerivedMcapPhase::Live;
                            }
                            recording.project_lifecycle();
                        });
                    }
                    Err(error) => {
                        let message = format!("could not start native recording: {error}");
                        let (message, report) = if raw_active {
                            (message, false)
                        } else {
                            queue.latch_failure(message)
                        };
                        update_recording_stats(&stats, &bus, |recording| {
                            if raw_active {
                                recording.derived.live_unavailable(message.clone());
                            } else {
                                recording.derived.phase = DerivedMcapPhase::Failed {
                                    outcome: wire::RecordingOutcome::AbortedIncomplete,
                                };
                                recording.error = Some(message.clone());
                            }
                            recording.project_lifecycle();
                        });
                        if !raw_active && report {
                            let _ = bus.publish_recording_failure("recording_start", &message);
                        }
                    }
                }
                drop(configuration);
                drop(path);
                queue.complete_start_operation(recorder.is_some());
            }
            RecorderItem::Input(RecorderInput::Batch(batch)) => {
                let bytes = batch
                    .retained_bytes()
                    .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
                if derived_suspended {
                    drop(batch);
                } else if let Some(active) = recorder.as_mut() {
                    match active.submit(batch) {
                        Ok(()) => {}
                        Err(error) => {
                            let raw_active = matches!(
                                recording_raw_state(&stats),
                                RawTrialState::Active | RawTrialState::Complete
                            );
                            if raw_active {
                                derived_suspended = true;
                                update_recording_stats(&stats, &bus, |recording| {
                                    recording.derived.live_unavailable(error);
                                    recording.project_lifecycle();
                                });
                            } else {
                                let (message, report) = queue.latch_failure(error);
                                update_recording_stats(&stats, &bus, |recording| {
                                    recording.error = Some(message.clone());
                                });
                                if report {
                                    let _ =
                                        bus.publish_recording_failure("recording_submit", &message);
                                }
                                finish_recording(
                                    &mut recorder,
                                    &stats,
                                    &queue,
                                    &bus,
                                    Some(message.clone()),
                                );
                            }
                        }
                    }
                } else {
                    drop(batch);
                }
                queue.complete_batch_operation(bytes);
            }
            RecorderItem::Input(RecorderInput::Piezo(batch)) => {
                let bytes = batch
                    .retained_bytes()
                    .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
                if derived_suspended {
                    drop(batch);
                } else if let Some(active) = recorder.as_mut() {
                    if let Err(error) = active.submit_piezo(batch) {
                        let raw_active = matches!(
                            recording_raw_state(&stats),
                            RawTrialState::Active | RawTrialState::Complete
                        );
                        if raw_active {
                            derived_suspended = true;
                            update_recording_stats(&stats, &bus, |recording| {
                                recording.derived.live_unavailable(error);
                                recording.project_lifecycle();
                            });
                        } else {
                            let (message, report) = queue.latch_failure(error);
                            update_recording_stats(&stats, &bus, |recording| {
                                recording.error = Some(message.clone());
                            });
                            if report {
                                let _ = bus.publish_recording_failure("recording_submit", &message);
                            }
                            finish_recording(
                                &mut recorder,
                                &stats,
                                &queue,
                                &bus,
                                Some(message.clone()),
                            );
                        }
                    }
                } else {
                    drop(batch);
                }
                queue.complete_batch_operation(bytes);
            }
            RecorderItem::Input(RecorderInput::Stop) => {
                if recorder.is_none() {
                    let raw_state = recording_raw_state(&stats);
                    let derived_unavailable = stats
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .recording
                        .derived
                        .is_unavailable();
                    if raw_state == RawTrialState::Complete && derived_unavailable {
                        complete_derived_recovery(&stats, &bus);
                        queue.complete_control_operation();
                        continue;
                    }
                    if queue.admission_failure().is_some() || raw_state != RawTrialState::Absent {
                        queue.complete_control_operation();
                        continue;
                    }
                    let _ = bus.publish_critical(error_packet(
                        "recording_stop",
                        "recording stop rejected because no recording is active",
                    ));
                    bus.force_diagnostics();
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
                queue.complete_control_operation();
            }
            RecorderItem::Input(RecorderInput::Abort(error)) => {
                if recorder.is_none() {
                    if recording_raw_state(&stats) == RawTrialState::Incomplete {
                        let (message, _) = queue.latch_failure(error);
                        let _ = bus.publish_recording_failure("recording_abort", &message);
                    }
                } else {
                    finish_recording(&mut recorder, &stats, &queue, &bus, Some(error));
                }
                queue.complete_control_operation();
            }
            RecorderItem::Input(RecorderInput::Shutdown) => {
                if recorder.is_none() {
                    let raw_state = recording_raw_state(&stats);
                    let derived_unavailable = stats
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .recording
                        .derived
                        .is_unavailable();
                    if raw_state == RawTrialState::Complete && derived_unavailable {
                        complete_derived_recovery(&stats, &bus);
                    }
                } else {
                    finish_recording(
                        &mut recorder,
                        &stats,
                        &queue,
                        &bus,
                        queue.admission_failure(),
                    );
                }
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

fn fail_preview(
    input: &LatestSlot<PreviewInput>,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
    category: &str,
    message: String,
) {
    stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .preview
        .error = Some(message.clone());
    input.close();
    publish_error(bus, category, &message);
    bus.wake_session();
}

fn preview_worker(
    input: Arc<LatestSlot<PreviewInput>>,
    dimensions: (u32, u32),
    initial_accumulation_ms: u32,
    initial_target_fps: u16,
    stats: Arc<Mutex<StreamStats>>,
    bus: Arc<OutputBus>,
) {
    let initial = match NativePreview::new_full_resolution(
        dimensions.0,
        dimensions.1,
        initial_accumulation_ms,
    ) {
        Ok(preview) => preview,
        Err(error) => {
            fail_preview(
                &input,
                &stats,
                &bus,
                "preview_init",
                format!("native preview could not initialize: {error}"),
            );
            return;
        }
    };
    let mut preview = initial;
    let mut generation = None;
    let mut display_policy = None::<native_display_policy::AutomaticDisplayController>;
    let mut sequence = 0u64;
    let mut cadence = DisplayCadence::new(initial_target_fps, Instant::now());
    let mut dirty = false;
    let mut paused = false;
    let mut processing = Duration::ZERO;
    let mut work = input.wait_take();
    loop {
        if let Some(next) = work.take() {
            let work = next;
            let changed = Some(work.settings.generation) != generation;
            if changed {
                let controller = match native_display_policy::AutomaticDisplayController::new(
                    work.settings.visualization(),
                ) {
                    Ok(controller) => controller,
                    Err(error) => {
                        fail_preview(&input, &stats, &bus, "preview_settings", error);
                        return;
                    }
                };
                if let Err(error) = preview.set_accumulation_ms(work.settings.accumulation_ms) {
                    fail_preview(
                        &input,
                        &stats,
                        &bus,
                        "preview_settings",
                        format!("native preview settings failed: {error}"),
                    );
                    return;
                }
                preview.reset();
                dirty = false;
                generation = Some(work.settings.generation);
                display_policy = Some(controller);
                cadence.set_target_fps(work.settings.target_fps, Instant::now());
            }
            {
                let mut status = stats
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                status.preview.paused = work.settings.paused;
                status.preview.applied_generation = work.settings.generation;
                status.preview.applied_settings = Some(work.settings.visualization());
                let applied = display_policy
                    .as_ref()
                    .expect("initialized display policy")
                    .applied();
                status.preview.accumulation_ms = applied.accumulation_ms;
                status.preview.display_policy = Some(applied);
                status.preview.error = None;
            }
            paused = work.settings.paused;
            if paused {
                dirty = false;
                bus.clear_frame();
            }
            if changed || work.batch.is_none() {
                bus.force_diagnostics();
                bus.wake_session();
            }
            if !paused && let Some(batch) = work.batch {
                let started = Instant::now();
                if let Some(applied) = display_policy
                    .as_mut()
                    .expect("initialized display policy")
                    .observe(&batch, started)
                {
                    if let Err(error) = preview.set_accumulation_ms(applied.accumulation_ms) {
                        fail_preview(&input, &stats, &bus, "preview_settings", error);
                        return;
                    }
                    let mut status = stats
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    status.preview.accumulation_ms = applied.accumulation_ms;
                    status.preview.display_policy = Some(applied);
                }
                if let Err(error) = preview.update(&batch) {
                    fail_preview(
                        &input,
                        &stats,
                        &bus,
                        "preview_update",
                        format!("native preview update failed: {error}"),
                    );
                    return;
                }
                processing += started.elapsed();
                dirty = true;
            }
        }
        if dirty && !paused && cadence.is_due(Instant::now()) {
            let started = Instant::now();
            let frame = match preview.frame() {
                Ok(frame) => frame,
                Err(error) => {
                    fail_preview(
                        &input,
                        &stats,
                        &bus,
                        "preview_frame",
                        format!("native preview frame failed: {error}"),
                    );
                    return;
                }
            };
            sequence = sequence.saturating_add(1);
            let packet = match frame_packet(&frame, sequence) {
                Ok(packet) => packet,
                Err(error) => {
                    fail_preview(&input, &stats, &bus, "preview_frame", error);
                    return;
                }
            };
            let replaced = bus.publish_frame(packet);
            let fps = cadence.published(Instant::now());
            {
                let mut status = stats
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                status.preview.sequence = sequence;
                status.preview.fps = fps;
                status.preview.processing_ms =
                    (processing + started.elapsed()).as_secs_f64() * 1000.0;
                if replaced {
                    status.preview.skipped_batches =
                        status.preview.skipped_batches.saturating_add(1);
                }
            }
            processing = Duration::ZERO;
            dirty = false;
            bus.request_diagnostics();
        }
        work = if dirty && !paused {
            input.wait_take_timeout(cadence.deadline().saturating_duration_since(Instant::now()))
        } else {
            input.wait_take()
        };
        if work.is_none() && input.counters().closed {
            break;
        }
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
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .preview
                .skipped_batches += 1;
            bus.request_diagnostics();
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
    result: Result<Option<NativeConfigurationSubmission>, NativeConfigurationError>,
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
                NativeConfigurationCallStatus::NotificationLost => {
                    native_configuration::failed_state(
                        pending_request.requested,
                        &pending_request.previous,
                        "camera SDK did not report configuration completion before the deadline"
                            .into(),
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
            publish_error(bus, "configuration_submission", &error.to_string());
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
    if matches!(result, Ok(None))
        && let Some(expired) = camera.expire_configuration_call(Instant::now())
    {
        reconcile_configuration_submission_result(Ok(Some(expired)), false, pending, current, bus)?;
    }
    let camera_closed = camera.is_closed();
    reconcile_configuration_submission_result(result, camera_closed, pending, current, bus)
}

#[cfg(test)]
fn queue_recording_start(
    queue: &RecorderQueue,
    path: &Path,
    pending: &Option<PendingSensorConfiguration>,
    state: Option<&configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    recording_requires_reopen: bool,
) -> Result<(), String> {
    queue_recording_start_with_context(
        queue,
        path,
        pending,
        state,
        capabilities_packet,
        recording_requires_reopen,
        &recording_context::RecordingContext::default(),
    )
}

#[cfg(test)]
fn queue_recording_start_with_context(
    queue: &RecorderQueue,
    path: &Path,
    pending: &Option<PendingSensorConfiguration>,
    state: Option<&configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    recording_requires_reopen: bool,
    context: &recording_context::RecordingContext,
) -> Result<(), String> {
    queue_recording_start_with_context_and_evidence(
        queue,
        path,
        pending,
        state,
        capabilities_packet,
        recording_requires_reopen,
        context,
        HotPixelRecordingEvidence::Unavailable("no_completed_baseline"),
    )
}

fn recording_start_configuration(
    path: &Path,
    pending: &Option<PendingSensorConfiguration>,
    state: Option<&configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    recording_requires_reopen: bool,
    context: &recording_context::RecordingContext,
    hot_pixel: HotPixelRecordingEvidence<'_>,
) -> Result<NativeRecordingConfiguration, String> {
    context.validate()?;
    if recording_requires_reopen {
        return Err(
            "Recording is blocked after an unverified live sensor update. Use Reconnect camera to re-establish the requested settings before recording."
                .into(),
        );
    }
    if let Some(request) = pending {
        return Err(format!(
            "camera configuration request {} has not returned",
            request.ticket.request_id
        ));
    }
    if let Some(state) = state
        && (state.apply_status == wire::ApplyStatus::DriverCallReturned
            || state.applied.as_ref() != Some(&state.requested))
    {
        return Err(
            "recording requires a completed configured camera reopen after a live SDK submission"
                .into(),
        );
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
    let mut snapshot =
        recording_configuration_snapshot(start_state.as_ref(), capabilities_packet, hot_pixel)?;
    snapshot.set_recording_context(context)?;
    Ok(snapshot)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn queue_recording_start_with_context_and_evidence(
    queue: &RecorderQueue,
    path: &Path,
    pending: &Option<PendingSensorConfiguration>,
    state: Option<&configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    recording_requires_reopen: bool,
    context: &recording_context::RecordingContext,
    hot_pixel: HotPixelRecordingEvidence<'_>,
) -> Result<(), String> {
    let snapshot = recording_start_configuration(
        path,
        pending,
        state,
        capabilities_packet,
        recording_requires_reopen,
        context,
        hot_pixel,
    )?;
    queue.push_control(RecorderInput::Start(path.to_path_buf(), snapshot))
}

fn reject_recording_start(
    stats: &Mutex<StreamStats>,
    queue: &RecorderQueue,
    bus: &OutputBus,
    path: &Path,
    recording_requested: bool,
    message: &str,
) -> Result<(), String> {
    let pending_control = queue.has_pending_control_operations();
    {
        let mut stats = stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !recording_requested
            && !pending_control
            && matches!(
                stats.recording.phase(),
                wire::RecordingPhase::Idle | wire::RecordingPhase::Completed
            )
        {
            stats.recording = RecordingStats {
                path: Some(path.to_string_lossy().into_owned()),
                error: Some(message.chars().take(512).collect()),
                ..RecordingStats::default()
            };
        }
    }
    bus.force_diagnostics();
    bus.publish_critical(error_packet(
        "recording_start",
        &message.chars().take(512).collect::<String>(),
    ))
}

struct RecordingStart<'a> {
    queue: &'a RecorderQueue,
    camera: Option<&'a NativeCamera>,
    info: &'a NativeDeviceInfo,
    pending_sensor: &'a Option<PendingSensorConfiguration>,
    pending_display: bool,
    configuration: &'a mut Option<configuration::ConfigurationState>,
    capabilities_packet: Option<&'a [u8]>,
    requires_reopen: bool,
    recording_requested: &'a mut bool,
    preview_settings: &'a mut PreviewSettings,
    preview_slot: &'a LatestSlot<PreviewInput>,
    stats: &'a Arc<Mutex<StreamStats>>,
    bus: &'a Arc<OutputBus>,
    hot_pixel: HotPixelRecordingEvidence<'a>,
    raw_recording: &'a mut Option<RawRecordingSession>,
    raw_finalize_active: bool,
}

impl RecordingStart<'_> {
    #[cfg(test)]
    fn submit(self, path: &Path, requested_accumulation: u32) -> Result<(), String> {
        self.submit_with_context(
            path,
            requested_accumulation,
            &recording_context::RecordingContext::default(),
        )
    }

    fn submit_with_context(
        self,
        path: &Path,
        requested_accumulation: u32,
        context: &recording_context::RecordingContext,
    ) -> Result<(), String> {
        let admission = (|| {
            let phase = self
                .stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .recording
                .phase();
            if let Some(reason) = camera_reopen_block_reason(
                self.pending_sensor.is_some(),
                *self.recording_requested,
                self.queue.has_pending_control_operations(),
                phase,
            ) {
                return Err(reason.to_owned());
            }
            if self.raw_finalize_active {
                return Err(
                    "raw EVT3 evidence from the previous recording is still finalizing".into(),
                );
            }
            if self.raw_recording.is_some() {
                return Err("a raw EVT3 trial recording is already active".into());
            }
            if let Some(error) = self.queue.admission_failure() {
                return Err(format!(
                    "recording is locked after a failed derived event MCAP: {error}"
                ));
            }
            if requested_accumulation > native_preview::MAX_ACCUMULATION_MS {
                return Err("requested preview accumulation exceeds 10000 ms".into());
            }
            if self.pending_display
                && requested_accumulation > 0
                && requested_accumulation != self.preview_settings.accumulation_ms
            {
                return Err("wait for the outstanding display settings before changing the recording preview window".into());
            }
            let mut configuration = self.configuration.clone();
            if requested_accumulation > 0
                && let Some(state) = configuration.as_mut()
            {
                state.visualization.accumulation_ms = requested_accumulation;
            }
            let snapshot = recording_start_configuration(
                path,
                self.pending_sensor,
                configuration.as_ref(),
                self.capabilities_packet,
                self.requires_reopen,
                context,
                self.hot_pixel,
            )?;
            let camera = self
                .camera
                .ok_or_else(|| "raw EVT3 evidence requires an open camera connection".to_owned())?;
            recording_destination_available(path)?;
            let sensor_clock_us = self
                .stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .acquisition
                .sensor_clock_us;
            let session = RawRecordingSession::create(RawEvidenceInput {
                recording_path: path,
                info: self.info,
                model: camera.model(),
                configuration: &snapshot,
                sensor_clock_start: SensorClockStartMicros::new(sensor_clock_us),
            })
            .map_err(|error| format!("could not create raw EVT3 evidence: {error}"))?;
            let raw_path = session.path().to_path_buf();
            if let Err(error) = camera.install_raw_block_sink(session.sink()) {
                let stop = session.stop(
                    || false,
                    || (NativeRawSinkTelemetry::default(), None),
                    Some(format!("raw EVT3 block sink installation failed: {error}")),
                );
                let report = stop.finish();
                apply_raw_stop(&report, self.stats, self.bus);
                return Err(format!(
                    "could not install the raw EVT3 block sink: {error}"
                ));
            }
            update_recording_stats(self.stats, self.bus, |recording| {
                recording.raw = RawRecordingStats {
                    path: Some(raw_path.to_string_lossy().into_owned()),
                    ..RawRecordingStats::default()
                };
                recording.path = Some(path.to_string_lossy().into_owned());
                recording.error = None;
                recording.derived = DerivedMcapStats {
                    phase: DerivedMcapPhase::Live,
                    path: Some(path.to_string_lossy().into_owned()),
                    ..DerivedMcapStats::default()
                };
                recording.project_lifecycle();
            });
            if let Err(error) = self
                .queue
                .push_control(RecorderInput::Start(path.to_path_buf(), snapshot))
            {
                let stop = stop_raw_recording(
                    camera,
                    session,
                    Some("the derived event MCAP start was refused".into()),
                );
                let report = stop.finish();
                apply_raw_stop(&report, self.stats, self.bus);
                return Err(format!(
                    "could not start the derived event MCAP after raw evidence activation: {error}"
                ));
            }
            Ok((configuration, session))
        })();
        match admission {
            Ok((configuration, session)) => {
                *self.configuration = configuration;
                *self.raw_recording = Some(session);
                if requested_accumulation > 0 {
                    self.preview_settings.accumulation_ms = requested_accumulation;
                    self.preview_settings.generation =
                        self.preview_settings.generation.saturating_add(1);
                    update_preview_slot(
                        self.preview_slot,
                        self.stats,
                        self.bus,
                        self.preview_settings,
                        None,
                    );
                }
                *self.recording_requested = true;
                Ok(())
            }
            Err(error) => reject_recording_start(
                self.stats,
                self.queue,
                self.bus,
                path,
                *self.recording_requested,
                &error,
            ),
        }
    }
}

fn should_stop_camera_loop(
    shutdown_requested: bool,
    terminal_error: Option<&str>,
    _pending: &Option<PendingSensorConfiguration>,
) -> bool {
    shutdown_requested || terminal_error.is_some()
}

fn reconcile_display_configuration(
    pending: &mut Option<PendingDisplayConfiguration>,
    current: &mut Option<configuration::ConfigurationState>,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
) -> Result<(), String> {
    let Some(request) = pending.as_ref() else {
        return Ok(());
    };
    let status = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let error = status.preview.error.clone();
    let applied = status.preview.applied_generation >= request.generation
        && status.preview.applied_settings.as_ref() == Some(&request.requested.visualization);
    drop(status);
    if error.is_none() && !applied {
        return Ok(());
    }
    let request = pending.take().expect("pending display request");
    let response = match error {
        Some(error) => {
            let mut failed =
                native_configuration::failed_state(request.requested, &request.previous, error);
            failed.visualization = request.previous.visualization;
            failed
        }
        None => native_configuration::unchanged_sensor_state(request.requested, &request.previous),
    };
    publish_configuration_state(bus, &response)?;
    *current = Some(response);
    Ok(())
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
    let mut stats = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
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
    bus.force_diagnostics();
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
    let model = camera
        .as_ref()
        .ok_or_else(|| "camera is already closed for reopen".to_owned())?
        .model()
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
    if *reopened.model() != model || reopened.info().serial != serial {
        return Err("reopened camera identity does not match the prior device".into());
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
    let current = VisualizationStats {
        generation: snapshot.generation,
        phase,
        sampled_events: snapshot.sampled_events,
        skipped_batches: snapshot.skipped_batches,
        queue_bytes: snapshot.queue_bytes,
        error: snapshot.error.clone(),
    };
    let (changed, critical) = {
        let mut stats = stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = &stats.visualization;
        let changed = *previous != current;
        let critical = previous.generation != current.generation
            || previous.phase != current.phase
            || previous.error != current.error;
        stats.visualization = current;
        (changed, critical)
    };
    if changed {
        if critical {
            bus.force_diagnostics();
        } else {
            bus.request_diagnostics();
        }
    }
}

fn reset_visualization_snapshot(stats: &Arc<Mutex<StreamStats>>, bus: &OutputBus) {
    let changed = {
        let mut stats = stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let changed = stats.visualization != VisualizationStats::default();
        stats.visualization = VisualizationStats::default();
        changed
    };
    if changed {
        bus.force_diagnostics();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewerDeployment {
    OwnedViewer,
    #[cfg(test)]
    Headless,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RerunStartRequest {
    Stream,
    #[cfg(test)]
    Record(PathBuf),
}

impl RerunStartRequest {
    fn session_kind(
        &self,
        deployment: ViewerDeployment,
    ) -> Result<native_rerun::SessionKind, String> {
        match (self, deployment) {
            (Self::Stream, ViewerDeployment::OwnedViewer) => {
                Ok(native_rerun::SessionKind::Streaming {
                    sink: native_rerun::StreamSink::Viewer,
                })
            }
            #[cfg(test)]
            (Self::Record(path), _) => {
                Ok(native_rerun::SessionKind::Recording { path: path.clone() })
            }
            #[cfg(test)]
            (Self::Stream, ViewerDeployment::Headless) => {
                Err("live Rerun streaming requires the owned Rerun viewer".into())
            }
        }
    }

    fn failure_kind(&self) -> native_rerun::SessionKind {
        match self {
            Self::Stream => native_rerun::SessionKind::Streaming {
                sink: native_rerun::StreamSink::Viewer,
            },
            #[cfg(test)]
            Self::Record(path) => native_rerun::SessionKind::Recording { path: path.clone() },
        }
    }
}

struct NativeRerunLifecycle {
    viewer: ViewerDeployment,
    session: Option<native_rerun::NativeRerun>,
    pending_start: Option<RerunStartRequest>,
    reported_failure_generation: Option<u64>,
    wake: SessionWake,
    target_fps: u16,
    signal: SignalConfig,
}

impl NativeRerunLifecycle {
    #[cfg(test)]
    fn new(viewer: ViewerDeployment) -> Self {
        Self::with_signal_config(viewer, SignalConfig::DEFAULT)
    }

    fn with_signal_config(viewer: ViewerDeployment, signal: SignalConfig) -> Self {
        Self {
            viewer,
            session: None,
            pending_start: None,
            reported_failure_generation: None,
            wake: Arc::new(|| {}),
            target_fps: 120,
            signal,
        }
    }

    fn start(
        &mut self,
        request: RerunStartRequest,
        dimensions: (u32, u32),
        stats: &Arc<Mutex<StreamStats>>,
        bus: &OutputBus,
    ) {
        let started = request
            .session_kind(self.viewer)
            .and_then(|kind| match kind {
                native_rerun::SessionKind::Streaming { .. } => {
                    native_rerun::NativeRerun::start_streaming_with_wake(
                        dimensions.0,
                        dimensions.1,
                        self.signal,
                        Arc::clone(&self.wake),
                    )
                }
                native_rerun::SessionKind::Recording { path } => {
                    native_rerun::NativeRerun::start_recording_with_wake(
                        path,
                        dimensions.0,
                        dimensions.1,
                        self.signal,
                        Arc::clone(&self.wake),
                    )
                }
            });
        match started {
            Ok(session) => {
                session.set_target_fps(self.target_fps);
                update_visualization_snapshot(stats, bus, &session.snapshot());
                self.session = Some(session);
            }
            Err(error) => {
                let failure = native_rerun::Snapshot {
                    generation: 0,
                    phase: native_rerun::Phase::Failed,
                    session_kind: request.failure_kind(),
                    recording_state: native_rerun::RecordingState::Failed,
                    sampled_events: 0,
                    skipped_batches: 0,
                    queue_bytes: 0,
                    error: Some(error.clone()),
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
            && let Some(request) = self.pending_start.take()
        {
            self.start(request, dimensions, stats, bus);
        }
    }
}

fn request_rerun_start(
    lifecycle: &mut NativeRerunLifecycle,
    request: RerunStartRequest,
    dimensions: (u32, u32),
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
) {
    if let Some(session) = lifecycle.session.as_ref() {
        if matches!(
            session.snapshot().phase,
            native_rerun::Phase::Disabled | native_rerun::Phase::Failed
        ) {
            lifecycle.pending_start = Some(request);
            session.request_shutdown();
        }
    } else {
        lifecycle.pending_start = None;
        lifecycle.start(request, dimensions, stats, bus);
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
        WorkerCommand::EnableRerun => {
            request_rerun_start(lifecycle, RerunStartRequest::Stream, dimensions, stats, bus);
        }
        #[cfg(test)]
        WorkerCommand::RecordRerun(path) => {
            request_rerun_start(
                lifecycle,
                RerunStartRequest::Record(path),
                dimensions,
                stats,
                bus,
            );
        }
        WorkerCommand::DisableRerun => {
            lifecycle.pending_start = None;
            if let Some(session) = lifecycle.session.as_ref() {
                session.request_shutdown();
                update_visualization_snapshot(stats, bus, &session.snapshot());
            } else {
                reset_visualization_snapshot(stats, bus);
            }
        }
        _ => publish_error(
            bus,
            "visualization",
            "unsupported Rerun command reached the Rerun handler",
        ),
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

fn drain_piezo(
    reader: &PiezoReader,
    receiver: &Receiver<PiezoBatch>,
    recorder_queue: &RecorderQueue,
    recording_requested: &mut bool,
    rerun: Option<&native_rerun::NativeRerun>,
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
) {
    let mut latest: Option<Arc<PiezoBatch>> = None;
    let mut received: u64 = 0;
    while let Ok(batch) = receiver.try_recv() {
        received = received.saturating_add(batch.samples.len() as u64);
        let batch = Arc::new(batch);
        if *recording_requested && recorder_queue.push_piezo(Arc::clone(&batch)).is_err() {
            *recording_requested = false;
            if let Some(error) = recorder_queue.take_unreported_failure() {
                let _ = bus.publish_recording_failure("recording_overflow", &error);
            }
        }
        if let Some(session) = rerun {
            session.submit_piezo(Arc::clone(&batch));
        }
        latest = Some(batch);
    }
    if let Some(batch) = latest
        && let Ok(packet) = capture_protocol_core::encode_piezo_batch(&batch)
    {
        bus.publish_piezo(packet);
    }
    let mut state = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.piezo.samples_received = state.piezo.samples_received.saturating_add(received);
    match reader.phase() {
        native_piezo::PiezoPhase::Absent => {
            state.piezo.phase = wire::PiezoPhase::Absent;
            state.piezo.port = None;
            state.piezo.message = None;
        }
        native_piezo::PiezoPhase::Connecting { port } => {
            state.piezo.phase = wire::PiezoPhase::Connecting;
            state.piezo.port = Some(port);
            state.piezo.message = None;
        }
        native_piezo::PiezoPhase::Streaming { port } => {
            state.piezo.phase = wire::PiezoPhase::Streaming;
            state.piezo.port = Some(port);
            state.piezo.message = None;
        }
        native_piezo::PiezoPhase::Failed { port, message } => {
            state.piezo.phase = wire::PiezoPhase::Failed;
            state.piezo.port = Some(port);
            state.piezo.message = Some(message);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CameraReadProgress {
    Continue,
    Finished,
}

#[derive(Debug, PartialEq, Eq)]
struct CameraReadFailure {
    category: &'static str,
    message: String,
}

impl CameraReadFailure {
    fn decode(message: String) -> Self {
        Self {
            category: "camera_decode",
            message,
        }
    }
}

struct CameraReadRouter<'a> {
    stats: &'a Arc<Mutex<StreamStats>>,
    bus: &'a Arc<OutputBus>,
    preview_slot: &'a LatestSlot<PreviewInput>,
    preview_settings: &'a PreviewSettings,
    rerun: Option<&'a native_rerun::NativeRerun>,
    recorder_queue: &'a RecorderQueue,
    recording_requested: &'a mut bool,
    last_diagnostic_clock_us: &'a mut u64,
    hot_pixel: &'a mut Option<HotPixelDetector>,
}

impl CameraReadRouter<'_> {
    fn route(
        &mut self,
        read: Result<NativeCameraRead, NativeAcquisitionError>,
    ) -> Result<CameraReadProgress, CameraReadFailure> {
        let batch = match read {
            Ok(NativeCameraRead::Wake) => return Ok(CameraReadProgress::Continue),
            Ok(NativeCameraRead::Finished) => return Ok(CameraReadProgress::Finished),
            Ok(NativeCameraRead::Batch(batch)) => batch,
            Err(error) => {
                return Err(CameraReadFailure {
                    category: error.category(),
                    message: format!("camera read failed: {error}"),
                });
            }
        };
        if batch.events.len() > MAX_NATIVE_BATCH_EVENTS {
            return Err(CameraReadFailure::decode(format!(
                "camera batch exceeded the {}-event contract",
                MAX_NATIVE_BATCH_EVENTS
            )));
        }
        {
            let mut status = self
                .stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if status.acquisition.first_sensor_clock_us.is_some()
                && batch.sensor_clock_us < status.acquisition.sensor_clock_us
            {
                return Err(CameraReadFailure::decode(format!(
                    "sensor clock regressed from {} to {} microseconds",
                    status.acquisition.sensor_clock_us, batch.sensor_clock_us
                )));
            }
            record_batch_stats(&mut status, &batch);
        }
        if let Some(hot_pixel) = self.hot_pixel.as_mut() {
            hot_pixel.observe(&batch);
        }
        if !self.preview_settings.paused {
            update_preview_slot(
                self.preview_slot,
                self.stats,
                self.bus,
                self.preview_settings,
                Some(Arc::clone(&batch)),
            );
        }
        route_native_batch(
            &batch,
            self.rerun,
            self.recorder_queue,
            self.recording_requested,
            self.bus,
        );
        if batch
            .sensor_clock_us
            .saturating_sub(*self.last_diagnostic_clock_us)
            >= 100_000
        {
            *self.last_diagnostic_clock_us = batch.sensor_clock_us;
            self.bus.request_diagnostics();
        }
        Ok(CameraReadProgress::Continue)
    }
}

struct CaptureWorkers {
    preview_input: Arc<LatestSlot<PreviewInput>>,
    recording_input: Arc<RecorderQueue>,
    preview: Option<thread::JoinHandle<()>>,
    recording: Option<thread::JoinHandle<()>>,
}

impl CaptureWorkers {
    fn finish(&mut self, error: Option<String>) -> Result<(), String> {
        self.preview_input.close();
        self.recording_input.close_for_shutdown(error);
        let preview_failed = self
            .preview
            .take()
            .is_some_and(|worker| worker.join().is_err());
        let recording_failed = self
            .recording
            .take()
            .is_some_and(|worker| worker.join().is_err());
        match (preview_failed, recording_failed) {
            (_, true) => Err("native recording bridge panicked during cleanup".into()),
            (true, false) => Err("native preview worker panicked during cleanup".into()),
            (false, false) => Ok(()),
        }
    }
}

impl Drop for CaptureWorkers {
    fn drop(&mut self) {
        if self.preview.is_some() || self.recording.is_some() {
            let _ = native_cleanup_owner::begin_cleanup();
            let _ = self.finish(Some(
                "capture workers dropped before explicit cleanup".into(),
            ));
        }
    }
}

fn spawn_raw_finalization(
    stop: RawRecordingStop,
    stats: Arc<Mutex<StreamStats>>,
    queue: Arc<RecorderQueue>,
    bus: Arc<OutputBus>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || finish_raw_recording(stop, &stats, &queue, &bus))
}

fn fail_raw_finalization_panic(
    stats: &Arc<Mutex<StreamStats>>,
    queue: &RecorderQueue,
    bus: &OutputBus,
) -> Option<String> {
    let message = {
        let mut stats = stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        stats.recording.raw.path.as_ref()?;
        let message =
            "raw EVT3 evidence finalization worker panicked; the completion marker is unconfirmed"
                .to_owned();
        stats.recording.raw.finalized = false;
        stats.recording.raw.outcome = wire::RecordingOutcome::FailedIncomplete;
        stats.recording.raw.error = Some(message.clone());
        stats.recording.project_lifecycle();
        message
    };
    bus.force_diagnostics();
    if let Err(error) = queue.push_control(RecorderInput::Abort(message.clone())) {
        publish_error(bus, "recording_raw_finalize", &error);
    }
    Some(message)
}

fn join_finished_raw_finalization(
    handle: &mut Option<thread::JoinHandle<()>>,
    stats: &Arc<Mutex<StreamStats>>,
    queue: &RecorderQueue,
    bus: &OutputBus,
) {
    if handle.as_ref().is_some_and(thread::JoinHandle::is_finished)
        && let Some(handle) = handle.take()
        && handle.join().is_err()
    {
        fail_raw_finalization_panic(stats, queue, bus);
    }
}

fn run_camera(
    accumulation_ms: u32,
    preview_fps: u16,
    bus: Arc<OutputBus>,
    stats: Arc<Mutex<StreamStats>>,
    recorder_queue: Arc<RecorderQueue>,
    interrupts: &InterruptNotifications,
) -> Result<u64, NativeWorkerFailure> {
    native_configuration::validate_visualization_settings(&configuration::VisualizationSettings {
        accumulation_ms,
        target_fps: preview_fps,
        ..Default::default()
    })?;
    let mut camera = Some(open_camera(None).map_err(NativeWorkerFailure::CameraOpen)?);
    let info = camera.as_ref().expect("opened camera").info().clone();
    let diagnostic_session_generation = native_configuration::session_generation();
    bus.set_session_generation(diagnostic_session_generation);
    if info.width == 0
        || info.height == 0
        || info.width > u16::MAX as u32
        || info.height > u16::MAX as u32
    {
        let _ = native_cleanup_owner::begin_cleanup();
        return Err("camera reported invalid sensor dimensions".into());
    }
    let dimensions = (info.width, info.height);
    let transport_telemetry = camera
        .as_ref()
        .expect("opened camera")
        .transport_telemetry_handle();
    let preview_slot = Arc::new(LatestSlot::new());
    {
        let mut status = stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        status.preview.accumulation_ms = accumulation_ms;
    }
    let preview_thread = {
        let input = Arc::clone(&preview_slot);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || {
            preview_worker(input, dimensions, accumulation_ms, preview_fps, stats, bus)
        })
    };
    let recorder_thread = {
        let info = info.clone();
        let queue = Arc::clone(&recorder_queue);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || recorder_worker(info, queue, stats, bus))
    };
    let mut workers = CaptureWorkers {
        preview_input: Arc::clone(&preview_slot),
        recording_input: Arc::clone(&recorder_queue),
        preview: Some(preview_thread),
        recording: Some(recorder_thread),
    };
    let mut configuration_state = None;
    let mut recording_capabilities_packet = None;

    let camera_cancel = Arc::new(Mutex::new(
        camera.as_ref().expect("opened camera").cancel_handle(),
    ));
    let cancel_for_reader = Arc::clone(&camera_cancel);
    let wake: SessionWake = Arc::new(move || {
        cancel_for_reader
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .wake();
    });
    bus.set_wake(Arc::clone(&wake));
    interrupts.set_wake(Arc::clone(&wake));
    let command_wake = Arc::clone(&wake);
    let (command_sender, command_receiver) = mpsc::sync_channel(16);
    let command_reader = start_control_reader(command_sender, move || {
        command_wake();
    });
    let mut preview_settings = PreviewSettings {
        accumulation_ms,
        target_fps: preview_fps,
        paused: false,
        generation: 0,
        display_mode: wire::DisplayMode::Manual,
        display_preset: wire::DisplayPreset::Balanced,
    };
    let mut recording_requested = false;
    let mut pending_sensor_configuration: Option<PendingSensorConfiguration> = None;
    let mut pending_display_configuration: Option<PendingDisplayConfiguration> = None;
    let mut terminal_error = None;
    let mut terminal_error_category = None;
    let mut shutdown_requested = false;
    let mut last_diagnostic_clock_us = 0;
    let (mut piezo_reader, piezo_receiver) = PiezoReader::start();
    let mut rerun_lifecycle =
        NativeRerunLifecycle::with_signal_config(ViewerDeployment::OwnedViewer, LIVE_SIGNAL_CONFIG);
    rerun_lifecycle.target_fps = preview_fps;
    rerun_lifecycle.wake = Arc::clone(&wake);
    let mut hot_pixel_detector: Option<HotPixelDetector> = None;
    let mut hot_pixel_profile = capture_protocol_core::HotPixelProfileState::Legacy;
    let mut hot_pixel_evidence = HotPixelEvidenceState::new();
    let mut raw_recording: Option<RawRecordingSession> = None;
    let mut raw_finalize: Option<thread::JoinHandle<()>> = None;

    let session_result = (|| -> Result<(), NativeWorkerFailure> {
        bus.publish_critical(ready_packet(&info, 0))?;
        let capabilities = if camera
            .as_ref()
            .expect("opened camera")
            .capabilities()
            .configuration
            .live_update
        {
            configuration_state = Some(native_configuration::initial_configuration_state(
                camera.as_ref().expect("opened camera"),
                diagnostic_session_generation,
                accumulation_ms,
                preview_fps,
            )?);
            native_configuration::evk4_capabilities()?
        } else {
            native_configuration::evk3_hd_capabilities()?
        };
        let packet = device_capabilities_packet(&capabilities)?;
        bus.publish_critical(packet.clone())?;
        recording_capabilities_packet = Some(packet);
        if let Some(state) = configuration_state.as_ref() {
            bus.set_session_generation(state.session_generation);
            publish_configuration_state(&bus, state)?;
        }
        hot_pixel_profile = capabilities.hot_pixel_profile;
        hot_pixel_detector = hot_pixel_profile
            .active()
            .map(HotPixelDetector::new)
            .transpose()
            .map_err(|error| error.to_string())?;
        if hot_pixel_detector.is_none() {
            hot_pixel_evidence.invalidate("unsupported_pixel_mask_profile");
        }
        bus.force_diagnostics();

        'camera_loop: loop {
            join_finished_raw_finalization(&mut raw_finalize, &stats, &recorder_queue, &bus);
            if let Some(error) = bus.output_error() {
                terminal_error = Some(error);
            }
            if recorder_queue.admission_failure().is_some()
                || stats
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .recording
                    .derived
                    .is_unavailable()
            {
                recording_requested = false;
            }
            if raw_recording.is_some()
                && let Some(failure) = camera
                    .as_ref()
                    .expect("active camera")
                    .raw_admission_failure()
            {
                let session = raw_recording.take().expect("active raw recording");
                recording_requested = false;
                let message = native_raw_admission_message(&failure);
                let stop = stop_raw_recording(
                    camera.as_ref().expect("active camera"),
                    session,
                    Some(message),
                );
                raw_finalize = Some(spawn_raw_finalization(
                    stop,
                    Arc::clone(&stats),
                    Arc::clone(&recorder_queue),
                    Arc::clone(&bus),
                ));
            }
            reconcile_display_configuration(
                &mut pending_display_configuration,
                &mut configuration_state,
                &stats,
                &bus,
            )?;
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
                            WorkerCommand::StartRecording(
                                path,
                                requested_accumulation,
                                context,
                            ) => {
                                RecordingStart {
                                    queue: &recorder_queue,
                                    camera: Some(camera.as_ref().expect("active camera")),
                                    info: &info,
                                    pending_sensor: &pending_sensor_configuration,
                                    pending_display: pending_display_configuration.is_some(),
                                    configuration: &mut configuration_state,
                                    capabilities_packet: recording_capabilities_packet.as_deref(),
                                    requires_reopen: camera
                                        .as_ref()
                                        .expect("active camera")
                                        .recording_requires_reopen(),
                                    recording_requested: &mut recording_requested,
                                    preview_settings: &mut preview_settings,
                                    preview_slot: &preview_slot,
                                    stats: &stats,
                                    bus: &bus,
                                    hot_pixel: hot_pixel_evidence.recording_evidence(),
                                    raw_recording: &mut raw_recording,
                                    raw_finalize_active: raw_finalize.is_some(),
                                }
                                .submit_with_context(
                                    &path,
                                    requested_accumulation,
                                    &context,
                                )?;
                            }
                            WorkerCommand::StopRecording => {
                                if raw_finalize.is_some() {
                                    continue;
                                }
                                recording_requested = false;
                                if let Some(session) = raw_recording.take() {
                                    let stop = stop_raw_recording(
                                        camera.as_ref().expect("active camera"),
                                        session,
                                        None,
                                    );
                                    raw_finalize = Some(spawn_raw_finalization(
                                        stop,
                                        Arc::clone(&stats),
                                        Arc::clone(&recorder_queue),
                                        Arc::clone(&bus),
                                    ));
                                } else {
                                    match recorder_queue.push_control(RecorderInput::Stop) {
                                        Ok(()) => {}
                                        Err(error) => publish_error(&bus, "recording_stop", &error),
                                    }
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
                            command
                            @ (WorkerCommand::EnableRerun | WorkerCommand::DisableRerun) => {
                                handle_rerun_command(
                                    &mut rerun_lifecycle,
                                    command,
                                    dimensions,
                                    &stats,
                                    &bus,
                                );
                            }
                            #[cfg(test)]
                            command @ WorkerCommand::RecordRerun(_) => {
                                handle_rerun_command(
                                    &mut rerun_lifecycle,
                                    command,
                                    dimensions,
                                    &stats,
                                    &bus,
                                );
                            }
                            command @ (WorkerCommand::Configure(_)
                            | WorkerCommand::Reconnect(_)) => {
                                let reconnect = matches!(&command, WorkerCommand::Reconnect(_));
                                let request = match command {
                                    WorkerCommand::Configure(request)
                                    | WorkerCommand::Reconnect(request) => request,
                                    _ => {
                                        publish_error(
                                            &bus,
                                            "control",
                                            "unexpected configuration command",
                                        );
                                        continue;
                                    }
                                };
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
                                let display_changed =
                                    request.visualization != previous.visualization;
                                let reject_reason = if pending_sensor_configuration.is_some()
                                    || pending_display_configuration.is_some()
                                {
                                    Some(
                                        "a previous camera configuration call is still pending"
                                            .to_owned(),
                                    )
                                } else if request.transport != previous.transport {
                                    Some("native transport changes require an explicit reopen and are not applied live".to_owned())
                                } else if let Err(error) =
                                    native_configuration::validate_visualization_settings(
                                        &request.visualization,
                                    )
                                {
                                    Some(error)
                                } else if (sensor_changed || reconnect) && display_changed {
                                    Some(
                                        "apply sensor and display changes in separate requests"
                                            .into(),
                                    )
                                } else if sensor_changed || reconnect {
                                    let phase = stats
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                                        .recording
                                        .phase();
                                    if recorder_queue.has_pending_control_operations()
                                        || recording_freezes_sensor_configuration(
                                            recording_requested,
                                            phase,
                                        )
                                        || recording_freezes_sensor_configuration(
                                            false,
                                            request.recording.phase,
                                        )
                                    {
                                        Some("trial-sensitive camera controls are locked while recording is starting, active, flushing or failed".to_owned())
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                };
                                if let Some(error) = reject_reason {
                                    let rejected = native_configuration::rejected_state(
                                        request, &previous, error,
                                    );
                                    publish_configuration_state(&bus, &rejected)?;
                                    configuration_state = Some(rejected);
                                    continue;
                                }
                                if !sensor_changed && !reconnect {
                                    if display_changed {
                                        preview_settings.accumulation_ms =
                                            request.visualization.accumulation_ms;
                                        preview_settings.target_fps =
                                            request.visualization.target_fps;
                                        preview_settings.display_mode =
                                            request.visualization.display_mode;
                                        preview_settings.display_preset =
                                            request.visualization.display_preset;
                                        preview_settings.generation =
                                            preview_settings.generation.saturating_add(1);
                                        rerun_lifecycle.target_fps =
                                            request.visualization.target_fps;
                                        if let Some(session) = rerun_lifecycle.session.as_ref() {
                                            session
                                                .set_target_fps(request.visualization.target_fps);
                                        }
                                        pending_display_configuration =
                                            Some(PendingDisplayConfiguration {
                                                generation: preview_settings.generation,
                                                requested: request.clone(),
                                                previous: previous.clone(),
                                            });
                                        configuration_state = Some(
                                            native_configuration::pending_state(request, &previous),
                                        );
                                        update_preview_slot(
                                            &preview_slot,
                                            &stats,
                                            &bus,
                                            &preview_settings,
                                            None,
                                        );
                                        continue;
                                    }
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
                                if reconnect {
                                    let capabilities =
                                        match native_configuration::evk4_capabilities() {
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
                                        Ok(_) => {}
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
                                    let recording_phase = stats
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                                        .recording
                                        .phase();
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
                                    let generation =
                                        match native_configuration::next_session_generation(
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
                                                terminal_error = Some(error);
                                                break 'camera_loop;
                                            }
                                        };
                                    let pending = native_configuration::pending_state(
                                        request.clone(),
                                        &previous,
                                    );
                                    publish_configuration_state(&bus, &pending)?;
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
                                    publish_hot_pixel_cancellation(&mut hot_pixel_detector, &bus)?;
                                    hot_pixel_evidence.invalidate_for_camera_reopen();
                                    rerun_lifecycle.pending_start = None;
                                    if let Some(session) = rerun_lifecycle.session.as_ref() {
                                        session.request_shutdown();
                                    }
                                    last_diagnostic_clock_us = 0;
                                    bus.force_diagnostics();
                                    let reopened = match reopen_camera_with_configuration(
                                        &mut camera,
                                        &sensor,
                                    ) {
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
                                    *camera_cancel
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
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
                                    recording_capabilities_packet =
                                        Some(reopened_capabilities_packet);
                                    configuration_state = Some(reopened_state);
                                    bus.set_session_generation(generation);
                                    bus.force_diagnostics();
                                    continue 'camera_loop;
                                }
                                let ticket = NativeConfigurationTicket {
                                    session_generation: request.session_generation,
                                    request_id: request.request_id,
                                };
                                let pending =
                                    native_configuration::pending_state(request, &previous);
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
                                    Ok(()) => {
                                        hot_pixel_evidence.invalidate_for_mask_apply();
                                    }
                                    Err(error) => {
                                        let pending_request =
                                        pending_sensor_configuration.take().expect(
                                            "registered configuration request before submission",
                                        );
                                        let rejected = native_configuration::rejected_state(
                                            pending_request.requested,
                                            &pending_request.previous,
                                            error.to_string(),
                                        );
                                        publish_configuration_state(&bus, &rejected)?;
                                        configuration_state = Some(rejected);
                                    }
                                }
                            }
                            WorkerCommand::StartHotPixelBaseline(generation) => {
                                let report = if recording_requested {
                                    rejected_hot_pixel_report(
                                        hot_pixel_profile,
                                        generation,
                                        info.width,
                                        info.height,
                                        NativeHotPixelStatus::RejectedNotIdle,
                                    )
                                } else if let Some(detector) = hot_pixel_detector.as_mut() {
                                    let sensor_clock_us = stats
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                                        .acquisition
                                        .sensor_clock_us;
                                    Some(detector.start(generation, sensor_clock_us))
                                } else {
                                    rejected_hot_pixel_report(
                                        hot_pixel_profile,
                                        generation,
                                        info.width,
                                        info.height,
                                        NativeHotPixelStatus::RejectedGeometry,
                                    )
                                };
                                match report {
                                    Some(report) => {
                                        bus.publish_critical(hot_pixel_report_packet(&report)?)?
                                    }
                                    None => publish_error(
                                        &bus,
                                        "hot_pixel_profile",
                                        "the worker has no pixel-mask profile for this camera; the hot-pixel baseline was not started",
                                    ),
                                }
                            }
                            WorkerCommand::StopHotPixelBaseline(generation) => {
                                let report = match hot_pixel_detector.as_mut() {
                                    Some(detector) => Some(detector.finish(generation)),
                                    None => rejected_hot_pixel_report(
                                        hot_pixel_profile,
                                        generation,
                                        info.width,
                                        info.height,
                                        NativeHotPixelStatus::RejectedGeometry,
                                    ),
                                };
                                match report {
                                    Some(report) => {
                                        if let Some(evidence) =
                                            HotPixelBaselineEvidence::from_report(&report)
                                        {
                                            hot_pixel_evidence.record(evidence);
                                        }
                                        bus.publish_critical(hot_pixel_report_packet(&report)?)?;
                                    }
                                    None => publish_error(
                                        &bus,
                                        "hot_pixel_profile",
                                        "the worker has no pixel-mask profile for this camera; the hot-pixel baseline could not be finalized",
                                    ),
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
            drain_piezo(
                &piezo_reader,
                &piezo_receiver,
                &recorder_queue,
                &mut recording_requested,
                rerun_lifecycle.session.as_ref(),
                &stats,
                &bus,
            );
            let read = {
                let active = camera.as_mut().expect("active camera");
                match active.configuration_call_deadline() {
                    Some(deadline) => active
                        .next_batch_timeout(deadline.saturating_duration_since(Instant::now())),
                    None => active.next_batch(),
                }
            };
            let progress = CameraReadRouter {
                stats: &stats,
                bus: &bus,
                preview_slot: &preview_slot,
                preview_settings: &preview_settings,
                rerun: rerun_lifecycle.session.as_ref(),
                recorder_queue: &recorder_queue,
                recording_requested: &mut recording_requested,
                last_diagnostic_clock_us: &mut last_diagnostic_clock_us,
                hot_pixel: &mut hot_pixel_detector,
            }
            .route(read);
            match progress {
                Ok(CameraReadProgress::Continue) => {}
                Ok(CameraReadProgress::Finished) => {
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
                Err(camera_error) => {
                    terminal_error_category = Some(camera_error.category);
                    terminal_error = Some(camera_error.message.clone());
                    if let Err(reconciliation_error) = reconcile_configuration_submission(
                        camera.as_mut().expect("active camera"),
                        &mut pending_sensor_configuration,
                        &mut configuration_state,
                        &bus,
                    ) {
                        terminal_error = Some(format!(
                            "{}; configuration reconciliation failed: {reconciliation_error}",
                            camera_error.message
                        ));
                    }
                    if pending_sensor_configuration.is_none() {
                        break;
                    }
                }
            }
        }
        Ok(())
    })();

    if let Err(error) = publish_hot_pixel_cancellation(&mut hot_pixel_detector, &bus) {
        terminal_error.get_or_insert(error);
    }
    if let Err(error) = native_cleanup_owner::begin_cleanup() {
        terminal_error.get_or_insert(error);
    }
    if let Err(error) = session_result {
        terminal_error_category = Some(error.category());
        terminal_error = Some(error.to_string());
    }
    if let Some(pending) = pending_sensor_configuration.take() {
        let state = native_configuration::failed_state(pending.requested, &pending.previous, "capture stopped before the configuration submission was reconciled; hardware completion is unknown".into());
        let _ = publish_configuration_state(&bus, &state);
    }
    if let Some(pending) = pending_display_configuration.take() {
        let state = native_configuration::failed_state(
            pending.requested,
            &pending.previous,
            "capture stopped before display settings were applied".into(),
        );
        let _ = publish_configuration_state(&bus, &state);
    }
    camera_cancel
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .interrupt();

    let rerun_cleanup = rerun_lifecycle.session.take().map(|session| {
        session.request_shutdown();
        let stopping = session.snapshot();
        let worker = thread::spawn(move || session.shutdown());
        (stopping, worker)
    });
    drop(command_reader);
    drain_piezo(
        &piezo_reader,
        &piezo_receiver,
        &recorder_queue,
        &mut recording_requested,
        None,
        &stats,
        &bus,
    );
    piezo_reader.shutdown();
    drain_piezo(
        &piezo_reader,
        &piezo_receiver,
        &recorder_queue,
        &mut recording_requested,
        None,
        &stats,
        &bus,
    );
    let raw_join_failure = match raw_finalize.take() {
        Some(handle) => {
            if handle.join().is_err() {
                fail_raw_finalization_panic(&stats, &recorder_queue, &bus)
            } else {
                None
            }
        }
        None => None,
    };
    let raw_shutdown_failure = if let Some(session) = raw_recording.take() {
        let message = terminal_error.clone().unwrap_or_else(|| {
            "capture stopped before the raw EVT3 evidence completion marker was written".into()
        });
        let stop = match camera.as_ref() {
            Some(camera) => stop_raw_recording(camera, session, Some(message.clone())),
            None => session.stop(
                || false,
                || (NativeRawSinkTelemetry::default(), None),
                Some(message),
            ),
        };
        apply_raw_stop(&stop.finish(), &stats, &bus)
    } else {
        None
    };
    let recorder_error = raw_shutdown_failure
        .or(raw_join_failure)
        .or(terminal_error.clone());
    if let Err(error) = workers.finish(recorder_error) {
        terminal_error.get_or_insert(error);
    }
    drop(camera.take());
    eprintln!(
        "NATIVE_RECORDING {}",
        recording_summary_text(
            &stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .recording
        )
    );
    eprintln!(
        "NATIVE_TRANSPORT {}",
        transport_summary_text(&transport_telemetry.snapshot(), NATIVE_TRANSPORT_BUDGET)
    );
    if let Some((mut stopping, worker)) = rerun_cleanup {
        let finished = match worker.join() {
            Ok(snapshot) => snapshot,
            Err(_) => {
                stopping.phase = native_rerun::Phase::Failed;
                stopping.error = Some("native Rerun shutdown worker panicked".into());
                stopping
            }
        };
        if let Some(error) = finished.error.as_ref() {
            terminal_error.get_or_insert_with(|| error.clone());
            publish_error(&bus, "visualization", error);
        }
        update_visualization_snapshot(&stats, &bus, &finished);
    }
    let total_events = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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

struct CameraArguments {
    accumulation_ms: u32,
    preview_fps: u16,
}

fn parse_arguments() -> Result<CameraArguments, String> {
    parse_argument_list(env::args().skip(1))
}

fn parse_argument_list(arguments: impl Iterator<Item = String>) -> Result<CameraArguments, String> {
    let mut arguments = arguments;
    let mode = arguments.next().ok_or_else(|| {
        "usage: capture_native camera [--accumulation-ms N] [--preview-fps N]".to_owned()
    })?;
    if mode != "camera-isolated" {
        return Err(format!("unsupported native worker mode: {mode}"));
    }
    let mut accumulation_ms = 50;
    let mut preview_fps = 120;
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--accumulation-ms" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| "--accumulation-ms requires a value".to_owned())?;
                accumulation_ms = value
                    .parse()
                    .map_err(|_| "--accumulation-ms must be an unsigned integer".to_owned())?;
            }
            "--preview-fps" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| "--preview-fps requires a value".to_owned())?;
                preview_fps = value
                    .parse()
                    .map_err(|_| "--preview-fps must be an unsigned integer".to_owned())?;
            }
            other => {
                return Err(format!("unsupported native worker argument: {other}"));
            }
        }
    }
    if !(1..=240).contains(&preview_fps) {
        return Err("--preview-fps must be between 1 and 240".to_owned());
    }
    Ok(CameraArguments {
        accumulation_ms,
        preview_fps,
    })
}

fn run_owned_native_capture() -> ExitCode {
    let executable = match env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            eprintln!("cannot resolve the isolated native capture executable: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut worker = std::process::Command::new(&executable);
    worker.arg("camera-isolated").args(env::args_os().skip(2));
    let directory = backend_paths::rerun_app().join("Contents/MacOS");
    let viewer = ["Rerun", "rerun"]
        .into_iter()
        .map(|name| directory.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| directory.join("Rerun"));
    native_cleanup_owner::run(
        worker,
        move |port| {
            let mut command = std::process::Command::new(&executable);
            command.arg("viewer-exec").arg(&viewer).args([
                format!("--port={port}"),
                "--memory-limit=75%".into(),
                "--server-memory-limit=1GiB".into(),
                "--expect-data-soon".into(),
                "--hide-welcome-screen".into(),
            ]);
            command
        },
        |packet| {
            matches!(
                decode_control(packet),
                Ok(WorkerCommand::Shutdown | WorkerCommand::Fatal(_))
            )
        },
    )
}

fn main() -> ExitCode {
    if env::args().nth(1).as_deref() == Some("viewer-exec") {
        return native_rerun::exec_viewer();
    }
    if env::args().nth(1).as_deref() == Some("camera") {
        return run_owned_native_capture();
    }
    if let Err(error) = native_cleanup_owner::require_owner() {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    let interrupts = match InterruptNotifications::new() {
        Ok(interrupts) => interrupts,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let started = Instant::now();
    let bus = Arc::new(OutputBus::default());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let recorder_queue = Arc::new(RecorderQueue::new());
    let writer = output_writer(
        Arc::clone(&bus),
        Arc::clone(&stats),
        Arc::clone(&recorder_queue),
    );
    let mut result = match parse_arguments() {
        Ok(arguments) => run_camera(
            arguments.accumulation_ms,
            arguments.preview_fps,
            Arc::clone(&bus),
            Arc::clone(&stats),
            Arc::clone(&recorder_queue),
            &interrupts,
        ),
        Err(error) => Err(error.into()),
    };
    if let Err(error) = native_cleanup_owner::begin_cleanup() {
        result = Err(error.into());
    }
    let total_events = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
    let (final_generation, final_sequence) = bus.next_diagnostic_tag();
    let final_diagnostics = diagnostics_packet(
        &stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        recorder_queue.pending_bytes(),
        final_generation,
        final_sequence,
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
    if env::var_os("CAPTURE_NATIVE_METRICS").is_some() {
        eprintln!(
            "CAPTURE_NATIVE_METRICS {}",
            bus.diagnostics_counters().render()
        );
    }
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

    fn recording_with_lifecycle(lifecycle: RecordingLifecycle) -> RecordingStats {
        let mut recording = RecordingStats::default();
        match lifecycle {
            RecordingLifecycle::Idle => {}
            RecordingLifecycle::Starting => {
                recording.derived.phase = DerivedMcapPhase::Starting;
            }
            RecordingLifecycle::Recording => {
                recording.raw.path = Some("existing.evt3".into());
                recording.derived.phase = DerivedMcapPhase::Live;
            }
            RecordingLifecycle::Flushing => {
                recording.raw.path = Some("existing.evt3".into());
                recording.raw.finalized = true;
                recording.raw.outcome = wire::RecordingOutcome::Completed;
                recording.derived.phase = DerivedMcapPhase::Live;
            }
            RecordingLifecycle::Completed => {
                recording.raw.path = Some("existing.evt3".into());
                recording.raw.finalized = true;
                recording.raw.outcome = wire::RecordingOutcome::Completed;
                recording.derived.phase = DerivedMcapPhase::Complete;
            }
            RecordingLifecycle::Failed { outcome } => {
                recording.raw.path = Some("existing.evt3".into());
                recording.raw.outcome = outcome;
            }
        }
        recording.project_lifecycle();
        assert_eq!(recording.lifecycle, lifecycle);
        recording
    }

    #[test]
    fn diagnostics_counters_render_published_coalesced_and_forced_packets() {
        let counters = DiagnosticsCounters {
            requested: 9,
            published: 2,
            coalesced: 6,
            forced: 1,
        };
        assert_eq!(
            counters.render(),
            "diagnostics_requested=9 diagnostics_published=2 diagnostics_coalesced=6 diagnostics_forced=1"
        );
    }

    #[test]
    fn diagnostics_coalescer_bounds_repeated_preview_requests() {
        let start = Instant::now();
        let mut coalescer = DiagnosticsCoalescer::default();
        let mut clock = start;
        let mut publications = 0u64;
        for frame in 0..600u64 {
            coalescer.request(clock, DiagnosticsPriority::Coalesced);
            while let Some(ticket) = coalescer.take(clock) {
                coalescer.complete(clock, ticket);
                publications += 1;
            }
            clock = start + Duration::from_millis(frame * 8 + 1);
        }
        assert!((20..=40).contains(&publications), "{publications}");
        let counters = coalescer.counters();
        assert_eq!(counters.requested, 600);
        assert_eq!(counters.published, publications);
        assert!(counters.coalesced > 500);
    }

    #[test]
    fn forced_diagnostics_bypass_the_minimum_interval() {
        let start = Instant::now();
        let mut coalescer = DiagnosticsCoalescer::default();
        coalescer.request(start, DiagnosticsPriority::Coalesced);
        let initial = coalescer.take(start).expect("initial publication");
        coalescer.complete(start, initial);
        let early = start + Duration::from_millis(10);
        coalescer.request(early, DiagnosticsPriority::Coalesced);
        assert!(coalescer.take(early).is_none());
        coalescer.request(early, DiagnosticsPriority::Forced);
        let forced = coalescer.take(early).expect("forced publication");
        assert!(forced.forced);
        coalescer.complete(early, forced);
        let counters = coalescer.counters();
        assert_eq!(counters.published, 2);
        assert_eq!(counters.forced, 1);
        assert_eq!(counters.coalesced, 1);
    }

    #[test]
    fn request_during_diagnostics_publication_yields_exactly_one_successor() {
        let start = Instant::now();
        let mut coalescer = DiagnosticsCoalescer::default();
        coalescer.request(start, DiagnosticsPriority::Coalesced);
        let initial = coalescer.take(start).expect("initial publication");
        let during = start + Duration::from_millis(1);
        for _ in 0..64 {
            coalescer.request(during, DiagnosticsPriority::Coalesced);
        }
        coalescer.complete(during, initial);
        assert!(coalescer.take(during).is_none());
        let after_interval = during + DIAGNOSTICS_MIN_INTERVAL;
        let successor = coalescer
            .take(after_interval)
            .expect("newer request was lost");
        assert!(!successor.forced);
        coalescer.complete(after_interval, successor);
        assert!(coalescer.take(after_interval).is_none());
        let counters = coalescer.counters();
        assert_eq!(counters.requested, 65);
        assert_eq!(counters.published, 2);
        assert_eq!(counters.coalesced, 63);
    }

    #[test]
    fn repeated_preview_requests_publish_one_diagnostics_packet() {
        let bus = OutputBus::default();
        for _ in 0..512 {
            bus.request_diagnostics();
        }
        let pending = bus.diagnostics_counters();
        assert_eq!(pending.requested, 512);
        assert_eq!(pending.published, 0);
        let ticket = match bus.wait_next() {
            Some(OutputItem::Diagnostics(ticket)) => ticket,
            _ => panic!("preview requests did not publish diagnostics"),
        };
        bus.complete_diagnostics(ticket);
        let counters = bus.diagnostics_counters();
        assert_eq!(counters.published, 1);
        assert_eq!(counters.coalesced, 511);
    }

    #[test]
    fn recording_phase_change_forces_diagnostics_publication() {
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = OutputBus::default();
        update_recording_stats(&stats, &bus, |recording| {
            recording.derived.phase = DerivedMcapPhase::Starting;
            recording.path = Some("forced-transition.mcap".into());
            recording.project_lifecycle();
        });
        assert_eq!(bus.diagnostics_counters().requested, 1);
        assert!(bus.diagnostics_pending_forced());
        let ticket = match bus.wait_next() {
            Some(OutputItem::Diagnostics(ticket)) => ticket,
            _ => panic!("recording phase change did not publish diagnostics"),
        };
        bus.complete_diagnostics(ticket);
        let counters = bus.diagnostics_counters();
        assert_eq!(counters.published, 1);
        assert_eq!(counters.forced, 1);
    }

    #[test]
    fn recording_progress_update_does_not_force_diagnostics_publication() {
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = OutputBus::default();
        update_recording_stats(&stats, &bus, |recording| {
            recording.derived.events_written = 4096;
            recording.derived.bytes_written = 8192;
        });
        assert_eq!(bus.diagnostics_counters().requested, 1);
        assert!(!bus.diagnostics_pending_forced());
    }

    fn native_rerun_snapshot(generation: u64) -> native_rerun::Snapshot {
        native_rerun::Snapshot {
            generation,
            phase: native_rerun::Phase::Connecting,
            session_kind: native_rerun::SessionKind::Streaming {
                sink: native_rerun::StreamSink::Viewer,
            },
            recording_state: native_rerun::RecordingState::NotRecording,
            sampled_events: 120,
            skipped_batches: 2,
            queue_bytes: 4096,
            error: None,
        }
    }

    #[test]
    fn visualization_idle_snapshot_republishes_nothing() {
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = OutputBus::default();
        let snapshot = native_rerun_snapshot(7);
        update_visualization_snapshot(&stats, &bus, &snapshot);
        assert_eq!(bus.diagnostics_counters().requested, 1);
        update_visualization_snapshot(&stats, &bus, &snapshot);
        assert_eq!(bus.diagnostics_counters().requested, 1);
    }

    #[test]
    fn visualization_snapshot_progress_requests_one_publication() {
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = OutputBus::default();
        let snapshot = native_rerun_snapshot(7);
        update_visualization_snapshot(&stats, &bus, &snapshot);
        let ticket = match bus.wait_next() {
            Some(OutputItem::Diagnostics(ticket)) => ticket,
            _ => panic!("initial visualization snapshot did not publish diagnostics"),
        };
        bus.complete_diagnostics(ticket);
        let mut advanced = snapshot.clone();
        advanced.sampled_events += 32;
        advanced.skipped_batches += 1;
        advanced.queue_bytes = 2048;
        update_visualization_snapshot(&stats, &bus, &advanced);
        assert_eq!(bus.diagnostics_counters().requested, 2);
        assert!(!bus.diagnostics_pending_forced());
    }

    #[test]
    fn idle_native_rerun_lifecycle_publishes_nothing() {
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = OutputBus::default();
        let mut lifecycle = NativeRerunLifecycle::new(ViewerDeployment::Headless);
        lifecycle.poll((640, 480), &stats, &bus);
        assert_eq!(bus.diagnostics_counters().requested, 0);
    }

    fn unavailable_recording_start(path: PathBuf) -> RecorderInput {
        RecorderInput::Start(
            path,
            recording_configuration_snapshot(
                None,
                None,
                HotPixelRecordingEvidence::Unavailable("no_completed_baseline"),
            )
            .expect("explicit unavailable recording snapshot"),
        )
    }

    const NO_HOT_PIXEL_EVIDENCE: HotPixelRecordingEvidence<'static> =
        HotPixelRecordingEvidence::Unavailable("no_completed_baseline");

    const ALTERNATE_TEST_PIXEL_MASK_PROFILE: PixelMaskProfile = PixelMaskProfile {
        sensor_width: 320,
        sensor_height: 240,
        maximum_entries: 32,
        code_bits: 17,
        word_count: 9,
        word_bits: 64,
        encoding: PixelMaskEncoding::RowMajorCode { index_offset: 1 },
    };
    const ALTERNATE_TEST_DETECTION_PROFILE: HotPixelDetectionProfile = HotPixelDetectionProfile {
        median_multiplier: 25,
        minimum_events: 2,
        candidate_limit: 5,
        baseline_window: Duration::from_secs(2),
    };

    fn hot_pixel_evidence_fixture() -> HotPixelBaselineEvidence {
        let mut candidates = [HotPixelCandidate {
            x: 0,
            y: 0,
            event_count: 0,
            rate_hz: 0.0,
        }; HOT_PIXEL_EVIDENCE_CANDIDATES];
        candidates[0] = HotPixelCandidate {
            x: 3,
            y: 2,
            event_count: 1_200,
            rate_hz: 600.0,
        };
        candidates[1] = HotPixelCandidate {
            x: 4,
            y: 1,
            event_count: 42,
            rate_hz: 21.0,
        };
        let mut pixel_mask = vec![0_u64; ALTERNATE_TEST_PIXEL_MASK_PROFILE.word_count];
        ALTERNATE_TEST_PIXEL_MASK_PROFILE
            .place_pixel(&mut pixel_mask, 0, 3, 2)
            .unwrap();
        ALTERNATE_TEST_PIXEL_MASK_PROFILE
            .place_pixel(&mut pixel_mask, 1, 4, 1)
            .unwrap();
        HotPixelBaselineEvidence {
            status: NativeHotPixelStatus::Completed,
            generation: 7,
            mask_profile: ALTERNATE_TEST_PIXEL_MASK_PROFILE,
            detection_profile: ALTERNATE_TEST_DETECTION_PROFILE,
            sensor_width: ALTERNATE_TEST_PIXEL_MASK_PROFILE.sensor_width,
            sensor_height: ALTERNATE_TEST_PIXEL_MASK_PROFILE.sensor_height,
            window_duration_us: 2_000_000,
            sampled_event_count: 5_000,
            median_rate_hz: 2.5,
            threshold_rate_hz: 250.0,
            candidate_count: 2,
            overflow_count: 3,
            pixel_mask,
            candidates,
            candidate_summary_count: 2,
        }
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
        wire::size_prefixed_root_as_envelope_with_opts(
            &flatbuffers::VerifierOptions::default(),
            packet,
        )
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
            let packet = diagnostics_packet(&stats, 0, 1, 1);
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
        assert_eq!(snapshot.recording.phase(), wire::RecordingPhase::Idle);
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
            Some(OutputItem::Diagnostics(_)) => panic!("configuration emitted diagnostics first"),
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
            thread::spawn(move || preview_worker(input, (1, 1), 10, 120, stats, bus))
        };

        assert!(
            input
                .publish(PreviewInput {
                    batch: None,
                    settings: PreviewSettings {
                        accumulation_ms: 0,
                        target_fps: 120,
                        paused: true,
                        generation: 1,
                        display_mode: wire::DisplayMode::Manual,
                        display_preset: wire::DisplayPreset::Balanced,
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
    fn lost_configuration_completion_publishes_failed_terminal_state_without_acknowledgement() {
        let owner = pending_configuration_fixture();
        let previous = owner.previous.clone();
        let ticket = owner.ticket;
        let mut pending = Some(owner);
        let mut current = Some(previous.clone());
        let bus = OutputBus::default();

        reconcile_configuration_submission_result(
            Ok(Some(NativeConfigurationSubmission {
                ticket,
                status: NativeConfigurationCallStatus::NotificationLost,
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
        assert_eq!(current.apply_status, wire::ApplyStatus::Failed);
        assert_eq!(
            current.acknowledged_request_id,
            previous.acknowledged_request_id
        );
        assert!(
            current
                .error
                .as_deref()
                .is_some_and(|error| error.contains("did not report configuration completion")),
            "{:?}",
            current.error
        );
        let packet = next_packet(&bus);
        let decoded =
            configuration::decode_configuration_state(&packet, Some(73), Some(1), None).unwrap();
        assert_eq!(decoded, current);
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
            Err(NativeConfigurationError::SubmissionNotificationsClosed),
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
    fn pending_configuration_blocks_record_start_but_does_not_block_shutdown() {
        let owner = pending_configuration_fixture();
        let queue = RecorderQueue::new();
        let path = PathBuf::from("synthetic-labeled-fixture.mcap");
        assert!(queue_recording_start(&queue, &path, &Some(owner), None, None, false).is_err());
        assert!(queue.state.lock().unwrap().items.is_empty());

        assert!(should_stop_camera_loop(
            true,
            None,
            &Some(pending_configuration_fixture())
        ));
        assert!(should_stop_camera_loop(
            false,
            Some("worker is stopping"),
            &Some(pending_configuration_fixture())
        ));
        assert!(should_stop_camera_loop(true, None, &None));
        assert!(queue_recording_start(&queue, &path, &None, None, None, false).is_ok());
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
    fn control_decoder_preserves_explicit_reconnect_with_unchanged_settings() {
        let state = configuration_state_fixture();
        let packet = configuration::encode_camera_reconnect_request(&state).unwrap();
        let WorkerCommand::Reconnect(request) = decode_control(&packet).unwrap() else {
            panic!("reconnect intent was discarded");
        };
        assert_eq!(request, state);
        let ordinary = configuration::encode_configuration_state(&state).unwrap();
        let WorkerCommand::Configure(request) = decode_control(&ordinary).unwrap() else {
            panic!("ordinary configuration acquired reconnect intent");
        };
        assert_eq!(request, state);
    }

    #[test]
    fn control_decoder_preserves_recording_context_on_the_start_command() {
        let context = recording_context::RecordingContext {
            intent: recording_context::RecordingIntent::ResearchDeclared,
            loading_mode: recording_context::LoadingMode::Pressure,
            skin_sample: recording_context::ContextValue::Known("declared sample".into()),
            ..Default::default()
        };
        let packet =
            recording_context::encode_start_recording("/fixture.mcap", 50, &context).unwrap();
        let WorkerCommand::StartRecording(path, accumulation, decoded) =
            decode_control(&packet).unwrap()
        else {
            panic!("recording context must remain attached to StartRecording");
        };
        assert_eq!(path, PathBuf::from("/fixture.mcap"));
        assert_eq!(accumulation, 50);
        assert_eq!(decoded, context);
    }

    #[test]
    fn control_decoder_carries_hot_pixel_baseline_generations() {
        let start = capture_protocol_core::encode_hot_pixel_baseline_command(
            capture_protocol_core::CommandKind::StartHotPixelBaseline,
            41,
        )
        .unwrap();
        let WorkerCommand::StartHotPixelBaseline(41) = decode_control(&start).unwrap() else {
            panic!("hot-pixel baseline start generation was lost");
        };
        let stop = capture_protocol_core::encode_hot_pixel_baseline_command(
            capture_protocol_core::CommandKind::StopHotPixelBaseline,
            42,
        )
        .unwrap();
        let WorkerCommand::StopHotPixelBaseline(42) = decode_control(&stop).unwrap() else {
            panic!("hot-pixel baseline stop generation was lost");
        };
        let missing = capture_protocol_core::encode_command(
            capture_protocol_core::CommandKind::StartHotPixelBaseline,
            "",
            0,
        );
        assert!(matches!(
            decode_control(&missing).unwrap(),
            WorkerCommand::Unsupported(message) if message.contains("nonzero generation")
        ));
        assert!(
            capture_protocol_core::encode_hot_pixel_baseline_command(
                capture_protocol_core::CommandKind::StartHotPixelBaseline,
                0,
            )
            .is_err()
        );
    }

    #[test]
    fn rerun_stream_command_is_view_only_and_rejects_a_recording_path() {
        let stream = capture_protocol_core::encode_command(
            capture_protocol_core::CommandKind::EnableRerun,
            "",
            0,
        );
        assert!(matches!(
            decode_control(&stream).unwrap(),
            WorkerCommand::EnableRerun
        ));
        let recording = capture_protocol_core::encode_command(
            capture_protocol_core::CommandKind::EnableRerun,
            "/fixture/view.rrd",
            0,
        );
        assert!(matches!(
            decode_control(&recording).unwrap(),
            WorkerCommand::Unsupported(message) if message.contains("view-only")
        ));
    }

    #[test]
    fn hot_pixel_report_packet_preserves_candidates_mask_and_rejections() {
        let profile = HotPixelProfile {
            mask: ALTERNATE_TEST_PIXEL_MASK_PROFILE,
            detection: ALTERNATE_TEST_DETECTION_PROFILE,
        };
        let mut pixel_mask = vec![0_u64; profile.mask.word_count];
        profile
            .mask
            .place_pixel(&mut pixel_mask, 0, 17, 23)
            .unwrap();
        let report = NativeHotPixelReport {
            status: NativeHotPixelStatus::Completed,
            generation: 4,
            mask_profile: profile.mask,
            detection_profile: profile.detection,
            sensor_width: profile.mask.sensor_width,
            sensor_height: profile.mask.sensor_height,
            start_sensor_time_us: 100,
            end_sensor_time_us: 1_000_100,
            window_duration_us: 1_000_000,
            sampled_event_count: 3,
            median_rate_hz: 1.0,
            threshold_rate_hz: 25.0,
            candidate_count: 1,
            overflow_count: 0,
            candidates: vec![HotPixelCandidate {
                x: 17,
                y: 23,
                event_count: 3,
                rate_hz: 3.0,
            }],
            pixel_mask,
        };
        let decoded = capture_protocol_core::decode_hot_pixel_baseline_report(
            &hot_pixel_report_packet(&report).unwrap(),
        )
        .unwrap();
        assert_eq!(decoded.status, wire::HotPixelBaselineStatus::Completed);
        assert_eq!(decoded.generation, 4);
        assert_eq!(
            (decoded.sensor_width, decoded.sensor_height),
            (profile.mask.sensor_width, profile.mask.sensor_height)
        );
        assert_eq!(decoded.window_duration_us, 1_000_000);
        assert_eq!(decoded.sampled_event_count, 3);
        assert_eq!(decoded.candidate_count, 1);
        assert_eq!(decoded.candidates[0].x, 17);
        assert_eq!(decoded.candidates[0].y, 23);
        assert_eq!(
            decoded.profile,
            capture_protocol_core::HotPixelProfileState::Active(profile)
        );
        assert_eq!(decoded.pixel_mask.len(), profile.mask.word_count);
        assert_eq!(
            profile.mask.read_entry(&decoded.pixel_mask, 0),
            Some(23 * 320 + 17 + 1)
        );

        let rejected = rejected_hot_pixel_report(
            capture_protocol_core::HotPixelProfileState::Active(profile),
            9,
            profile.mask.sensor_width,
            profile.mask.sensor_height,
            NativeHotPixelStatus::RejectedNotIdle,
        )
        .unwrap();
        let decoded = capture_protocol_core::decode_hot_pixel_baseline_report(
            &hot_pixel_report_packet(&rejected).unwrap(),
        )
        .unwrap();
        assert_eq!(
            decoded.status,
            wire::HotPixelBaselineStatus::RejectedNotIdle
        );
        assert_eq!(decoded.generation, 9);
        assert_eq!(decoded.pixel_mask, vec![0; profile.mask.word_count]);
    }

    #[test]
    fn rejected_recording_start_preserves_stream_state_and_creates_no_file() {
        for requires_reopen in [true, false] {
            let scratch = ScratchDirectory::new();
            let path = scratch.path().join("unopened.mcap");
            let queue = RecorderQueue::new();
            let stats = Arc::new(Mutex::new(StreamStats::default()));
            {
                let mut stats = stats.lock().unwrap();
                stats.acquisition.sensor_clock_us = 987_654;
                stats.acquisition.total_events = 345;
                stats.preview.sequence = 17;
                stats.preview.accumulation_ms = 50;
                stats.visualization.phase = wire::VisualizationPhase::Connected;
                stats.visualization.sampled_events = 32;
                stats.recording = recording_with_lifecycle(RecordingLifecycle::Completed);
                stats.recording.derived.events_written = 200;
            }
            let bus = Arc::new(OutputBus::default());
            bus.publish_frame(vec![1, 2, 3]);
            let preview_slot = LatestSlot::new();
            let before_slot = preview_slot.counters();
            let mut preview_settings = PreviewSettings {
                accumulation_ms: 50,
                target_fps: 120,
                paused: false,
                generation: 8,
                display_mode: wire::DisplayMode::Manual,
                display_preset: wire::DisplayPreset::Balanced,
            };
            let mut configuration = configuration_state_fixture();
            if !requires_reopen {
                configuration.apply_status = wire::ApplyStatus::DriverCallReturned;
            }
            let original_configuration = configuration.clone();
            let mut configuration = Some(configuration);
            let mut recording_requested = false;
            let mut raw_recording = None;
            let info = NativeDeviceInfo {
                name: "synthetic-recording-start".into(),
                serial: "recording-start-test".into(),
                width: 1280,
                height: 720,
            };
            RecordingStart {
                queue: &queue,
                camera: None,
                info: &info,
                pending_sensor: &None,
                pending_display: false,
                configuration: &mut configuration,
                capabilities_packet: None,
                requires_reopen,
                recording_requested: &mut recording_requested,
                preview_settings: &mut preview_settings,
                preview_slot: &preview_slot,
                stats: &stats,
                bus: &bus,
                hot_pixel: NO_HOT_PIXEL_EVIDENCE,
                raw_recording: &mut raw_recording,
                raw_finalize_active: false,
            }
            .submit(&path, 80)
            .unwrap();

            assert!(!path.exists());
            assert!(queue.state.lock().unwrap().items.is_empty());
            assert!(!queue.has_pending_control_operations());
            assert!(!recording_requested);
            assert_eq!(configuration, Some(original_configuration));
            assert_eq!(preview_slot.counters(), before_slot);
            assert_eq!(preview_settings.accumulation_ms, 50);
            assert_eq!(preview_settings.generation, 8);
            assert!(!preview_settings.paused);
            assert_eq!(bus.state.lock().unwrap().frame, Some(vec![1, 2, 3]));
            let snapshot = stats.lock().unwrap();
            assert_eq!(snapshot.acquisition.sensor_clock_us, 987_654);
            assert_eq!(snapshot.acquisition.total_events, 345);
            assert_eq!(snapshot.preview.sequence, 17);
            assert_eq!(
                snapshot.visualization.phase,
                wire::VisualizationPhase::Connected
            );
            assert_eq!(snapshot.visualization.sampled_events, 32);
            assert_eq!(snapshot.recording.phase(), wire::RecordingPhase::Idle);
            assert!(!recording_freezes_sensor_configuration(
                false,
                snapshot.recording.phase()
            ));
            let packet = diagnostics_packet(&snapshot, 0, 1, 1);
            let recording = packet_envelope(&packet)
                .payload_as_diagnostics()
                .unwrap()
                .recording()
                .unwrap();
            assert_eq!(recording.path(), path.to_str());
            assert!(recording.error().is_some());
            assert!(!recording.finalized());
            assert_eq!(
                recording
                    .derived_mcap()
                    .map_or(0, |derived| derived.events_written()),
                0
            );
            assert_eq!(
                recording
                    .derived_mcap()
                    .map_or(0, |derived| derived.bytes_written()),
                0
            );
            drop(snapshot);
            let error_packet = next_packet(&bus);
            assert_eq!(
                packet_envelope(&error_packet)
                    .payload_as_session_error()
                    .unwrap()
                    .category(),
                Some("recording_start")
            );
            assert!(
                matches!(bus.wait_next(), Some(OutputItem::Packet(frame)) if frame == vec![1, 2, 3])
            );
            assert!(matches!(bus.wait_next(), Some(OutputItem::Diagnostics(_))));
        }
    }

    #[test]
    fn rejected_start_does_not_replace_an_active_or_failed_recording() {
        for lifecycle in [
            RecordingLifecycle::Recording,
            RecordingLifecycle::Failed {
                outcome: wire::RecordingOutcome::FailedIncomplete,
            },
        ] {
            let stats = Mutex::new(StreamStats::default());
            {
                let mut stats = stats.lock().unwrap();
                stats.recording = recording_with_lifecycle(lifecycle);
                stats.recording.path = Some("existing.mcap".into());
                stats.recording.derived.events_written = 19;
                stats.recording.error = Some("original recording status".into());
            }
            reject_recording_start(
                &stats,
                &RecorderQueue::new(),
                &OutputBus::default(),
                Path::new("rejected.mcap"),
                false,
                "start rejected",
            )
            .unwrap();
            let stats = stats.lock().unwrap();
            assert_eq!(stats.recording.phase(), lifecycle.phase());
            assert_eq!(stats.recording.path.as_deref(), Some("existing.mcap"));
            assert_eq!(stats.recording.derived.events_written, 19);
            assert_eq!(
                stats.recording.error.as_deref(),
                Some("original recording status")
            );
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
        let mut context = recording_context::RecordingContext {
            intent: recording_context::RecordingIntent::ResearchDeclared,
            loading_mode: recording_context::LoadingMode::Shear,
            skin_sample: recording_context::ContextValue::Known("frozen sample".into()),
            ..Default::default()
        };
        let expected_context = context.clone();

        queue_recording_start_with_context(
            &accepted,
            &path,
            &None,
            Some(&state),
            Some(&capabilities_packet),
            false,
            &context,
        )
        .expect("recording start admitted");
        context.skin_sample = recording_context::ContextValue::Known("later edit".into());
        assert_eq!(state, original);

        let queued_configuration = match accepted.wait_pop() {
            Some(RecorderItem::Input(RecorderInput::Start(queued_path, configuration))) => {
                assert_eq!(queued_path, path);
                configuration
            }
            _ => panic!("recording start was not admitted to the production recorder queue"),
        };
        let metadata: BTreeMap<_, _> = queued_configuration.metadata.iter().cloned().collect();
        assert_eq!(
            queued_configuration.recording_context().unwrap(),
            expected_context
        );
        assert_ne!(queued_configuration.recording_context().unwrap(), context);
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
            &path,
            &None,
            Some(&state),
            Some(&capabilities_packet),
            false,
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
            let bytes = batch.retained_bytes() + RECORDING_BATCH_HANDOFF_OVERHEAD;
            drop(batch);
            queue.complete_batch_operation(bytes);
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
    fn bridge_reserves_one_start_through_clone_and_active_recording() {
        let scratch = ScratchDirectory::new();
        let queue = RecorderQueue::new();
        let first = scratch.path().join("first.mcap");
        let second = scratch.path().join("second.mcap");
        queue
            .push_control(unavailable_recording_start(first))
            .unwrap();
        let reserved = queue.state.lock().unwrap().queued_configuration_bytes;
        assert!(reserved > 0);
        assert!(
            queue
                .push_control(unavailable_recording_start(second.clone()))
                .is_err()
        );
        let Some(RecorderItem::Input(RecorderInput::Start(path, configuration))) = queue.wait_pop()
        else {
            panic!("missing start");
        };
        assert_eq!(
            queue.state.lock().unwrap().queued_configuration_bytes,
            reserved
        );
        assert!(
            queue
                .push_control(unavailable_recording_start(second.clone()))
                .is_err()
        );
        drop(configuration);
        drop(path);
        queue.complete_start_operation(true);
        assert_eq!(queue.state.lock().unwrap().queued_configuration_bytes, 0);
        assert!(
            queue
                .push_control(unavailable_recording_start(second.clone()))
                .is_err()
        );
        queue.release_recording_start();
        queue
            .push_control(unavailable_recording_start(second))
            .unwrap();
    }

    #[test]
    fn bridge_accounts_inflight_batches_and_retained_capacity_without_queue_growth() {
        let queue = RecorderQueue::new();
        let info = NativeDeviceInfo {
            name: "synthetic".into(),
            serial: "no-camera".into(),
            width: 1,
            height: 1,
        };
        let reserve = queue.external_reserve_bytes(&info);
        let capacity = queue.state.lock().unwrap().items.capacity();
        let mut admitted = 0;
        loop {
            let batch = Arc::new(NativeBatch {
                events: Vec::new(),
                triggers: Vec::new(),
                sensor_clock_us: admitted,
                received_at: Instant::now(),
                health: None,
            });
            if queue.push_batch(batch).is_err() {
                break;
            }
            admitted += 1;
        }
        assert!(admitted > 1000);
        for _ in 0..admitted {
            let bytes_before_pop = queue.pending_bytes();
            let Some(RecorderItem::Input(RecorderInput::Batch(batch))) = queue.wait_pop() else {
                panic!("accepted batch missing");
            };
            let bytes = batch.retained_bytes() + RECORDING_BATCH_HANDOFF_OVERHEAD;
            assert_eq!(queue.pending_bytes(), bytes_before_pop);
            drop(batch);
            queue.complete_batch_operation(bytes);
            assert_eq!(queue.pending_bytes(), bytes_before_pop - bytes);
        }
        assert_eq!(queue.pending_bytes(), 0);
        for _ in 0..RECORDER_QUEUE_CONTROL_LIMIT {
            queue.push_control(RecorderInput::Stop).unwrap();
        }
        queue.close_for_shutdown(Some("synthetic queue teardown".into()));
        assert_eq!(queue.state.lock().unwrap().items.capacity(), capacity);
        while let Some(RecorderItem::Input(_)) = queue.wait_pop() {
            queue.complete_control_operation();
        }
        assert_eq!(queue.state.lock().unwrap().items.capacity(), capacity);
        assert_eq!(queue.external_reserve_bytes(&info), reserve);
        assert!(reserve < MAX_NATIVE_RECORDING_BYTES);
    }

    #[test]
    fn bridge_start_capacity_limit_rejects_before_file_creation() {
        let scratch = ScratchDirectory::new();
        let queue = RecorderQueue::new();
        let path = scratch.path().join("not-created.mcap");
        let mut configuration = NativeRecordingConfiguration::default();
        configuration.attachments.push((
            "synthetic".into(),
            "application/octet-stream".into(),
            Vec::with_capacity(RECORDER_START_CONFIGURATION_BYTES_LIMIT),
        ));
        assert!(
            queue
                .push_control(RecorderInput::Start(path.clone(), configuration))
                .unwrap_err()
                .contains("budget")
        );
        assert!(!path.exists());
        assert!(!queue.state.lock().unwrap().recording_start_reserved);
        assert_eq!(queue.state.lock().unwrap().queued_configuration_bytes, 0);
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
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .recording
            .clone();
        assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
        assert!(!recording.finalized());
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
                OutputItem::Diagnostics(ticket) => {
                    let packet = {
                        let snapshot = stats
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        diagnostics_packet(&snapshot, queue.pending_bytes(), 1, 1)
                    };
                    bus.complete_diagnostics(ticket);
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
        assert!(
            queue
                .push_control(unavailable_recording_start(queued_retry.clone()))
                .unwrap_err()
                .contains("already pending or active")
        );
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
        assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
        assert_eq!(
            recording.outcome(),
            wire::RecordingOutcome::AbortedIncomplete
        );
        assert!(!recording.finalized());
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
        assert!(bus.publish_terminal(finished_packet(0, 0.0, None)).is_ok());
        bus.close();
        let mut ordinary_packets = 0;
        let mut terminal_packets = 0;
        while let Some(item) = bus.wait_next() {
            if let OutputItem::Packet(packet) = item {
                match packet_envelope(&packet).payload_type() {
                    wire::Payload::SessionReady => ordinary_packets += 1,
                    wire::Payload::SessionFinished => terminal_packets += 1,
                    other => panic!("unexpected output packet {other:?}"),
                }
            }
        }
        assert_eq!(ordinary_packets, OUTPUT_CONTROL_LIMIT);
        assert_eq!(terminal_packets, 1);
    }

    fn raw_test_info() -> NativeDeviceInfo {
        NativeDeviceInfo {
            name: "Prophesee EVK4".into(),
            serial: "00000001".into(),
            width: 1280,
            height: 720,
        }
    }

    fn raw_test_configuration() -> NativeRecordingConfiguration {
        recording_configuration_snapshot(None, None, NO_HOT_PIXEL_EVIDENCE)
            .expect("unavailable recording snapshot")
    }

    #[test]
    fn raw_spec_reuses_recording_snapshot_manifest_and_typed_attachments() {
        let scratch = ScratchDirectory::new();
        let path = scratch.path().join("trial.mcap");
        let state = configuration_state_fixture();
        let capabilities =
            device_capabilities_packet(&native_configuration::evk4_capabilities().unwrap())
                .unwrap();
        let evidence = hot_pixel_evidence_fixture();
        let configuration = recording_start_configuration(
            &path,
            &None,
            Some(&state),
            Some(&capabilities),
            false,
            &recording_context::RecordingContext::default(),
            HotPixelRecordingEvidence::Available(&evidence),
        )
        .unwrap();
        let info = raw_test_info();
        let (raw_path, spec) = raw_evt3_spec(RawEvidenceInput {
            recording_path: &path,
            info: &info,
            model: &CameraModelId::new("prophesee_evk4"),
            configuration: &configuration,
            sensor_clock_start: SensorClockStartMicros::new(43_444_008),
        })
        .unwrap();
        assert_eq!(raw_path, scratch.path().join("trial.evt3"));
        assert_eq!(spec.version, native_raw_evt3::ContainerVersion::CURRENT);
        assert_eq!(spec.source.kind, SourceKind::Camera);
        assert_eq!(spec.source.model, SourceModel::PropheseeEvk4);
        assert_eq!(spec.source.name, info.name);
        assert_eq!(spec.source.serial, info.serial);
        assert_eq!(
            (spec.geometry.width_px, spec.geometry.height_px),
            (info.width, info.height)
        );
        assert_ne!(spec.session_id, [0_u8; 16]);
        assert_ne!(spec.created_unix_ns, 0);
        let manifest: BTreeMap<_, _> = spec
            .manifest_entries
            .iter()
            .map(|entry| (entry.key.as_str(), entry.value.as_str()))
            .collect();
        assert_eq!(
            manifest.get("configuration_state_status"),
            Some(&"available")
        );
        assert_eq!(
            manifest.get("device_capabilities_status"),
            Some(&"available")
        );
        assert_eq!(
            manifest.get("hot_pixel_baseline_status"),
            Some(&"COMPLETED")
        );
        assert_eq!(manifest.get("recording_context.schema_version"), Some(&"1"));
        assert_eq!(manifest.get("recording_context.intent"), Some(&"bench"));
        assert_eq!(
            spec.sensor_clock_start,
            SensorClockStartMicros::new(43_444_008)
        );
        assert!(manifest.values().all(|value| !value.is_empty()));
        assert_eq!(
            manifest.get("recording_context.skin_sample.state"),
            Some(&"unknown")
        );
        assert_eq!(
            manifest.get("recording_context.skin_sample.value"),
            Some(&native_raw_evt3::EMPTY_MANIFEST_VALUE)
        );
        RawEvt3Writer::create(&raw_path, spec.clone(), RawEvt3PoolConfig::default())
            .expect("default recording context must produce a writable raw EVT3 container");
        assert_eq!(spec.attachments.len(), 2);
        for (kind, name) in [
            (
                AttachmentKind::ConfigurationState,
                "configuration-state.pcapmsg",
            ),
            (
                AttachmentKind::DeviceCapabilities,
                "device-capabilities.pcapmsg",
            ),
        ] {
            let attachment = spec
                .attachments
                .iter()
                .find(|attachment| attachment.kind == kind)
                .expect("typed raw attachment");
            assert_eq!(attachment.name, name);
            let expected = configuration
                .attachments
                .iter()
                .find(|(candidate, _, _)| candidate == name)
                .expect("recording snapshot attachment")
                .2
                .clone();
            assert_eq!(attachment.payload, expected);
        }
    }

    #[test]
    fn raw_destination_refuses_existing_evidence_and_evt3_destinations() {
        let scratch = ScratchDirectory::new();
        let path = scratch.path().join("trial.mcap");
        let raw_path = raw_evidence_path(&path).unwrap();
        assert_eq!(raw_path, scratch.path().join("trial.evt3"));
        std::fs::write(&raw_path, b"existing evidence").unwrap();
        assert!(raw_destination_available(&raw_path).is_err());
        assert!(raw_evidence_path(&scratch.path().join("trial.evt3")).is_err());
        std::fs::write(&path, b"existing recording").unwrap();
        assert!(recording_destination_available(&path).is_err());
        let error = RawRecordingSession::create(RawEvidenceInput {
            recording_path: &path,
            info: &raw_test_info(),
            model: &CameraModelId::new("prophesee_evk4"),
            configuration: &raw_test_configuration(),
            sensor_clock_start: None,
        })
        .err()
        .expect("existing raw evidence is refused");
        assert!(error.contains("will not be overwritten"));
        assert_eq!(
            std::fs::read(&raw_path).unwrap(),
            b"existing evidence".to_vec()
        );
    }

    #[test]
    fn raw_sink_admits_exact_driver_blocks_and_stop_detaches_before_writer_take() {
        let scratch = ScratchDirectory::new();
        let path = scratch.path().join("trial.mcap");
        let session = RawRecordingSession::create(RawEvidenceInput {
            recording_path: &path,
            info: &raw_test_info(),
            model: &CameraModelId::new("prophesee_evk4"),
            configuration: &raw_test_configuration(),
            sensor_clock_start: None,
        })
        .unwrap();
        let sink = session.sink();
        let writer_slot = Arc::clone(&session.writer);
        let first = vec![0x11, 0x22, 0x33, 0x44];
        let second = vec![0x55, 0x66];
        sink.try_admit_block(
            NativeRawBlockReceipt {
                unix_ns: 1_000,
                monotonic_ns: 10,
            },
            &first,
        )
        .unwrap();
        sink.try_admit_block(
            NativeRawBlockReceipt {
                unix_ns: 1_100,
                monotonic_ns: 20,
            },
            &second,
        )
        .unwrap();
        let order = std::cell::RefCell::new(Vec::new());
        let stop = session.stop(
            || {
                order.borrow_mut().push("detach");
                assert!(writer_slot.lock().unwrap().is_some());
                true
            },
            || {
                order.borrow_mut().push("evidence");
                (
                    NativeRawSinkTelemetry {
                        raw_blocks_admitted: 2,
                        raw_bytes_admitted: (first.len() + second.len()) as u64,
                        raw_admission_failures: 0,
                    },
                    None,
                )
            },
            None,
        );
        assert_eq!(order.into_inner(), ["detach", "evidence"]);
        let report = stop.finish();
        assert!(report.receipt.is_some());
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = Arc::new(OutputBus::default());
        assert_eq!(apply_raw_stop(&report, &stats, &bus), None);
        let recovered = native_raw_evt3::RecoveredRecording::read(&report.path).unwrap();
        assert!(matches!(
            recovered.outcome,
            native_raw_evt3::RecoveryOutcome::Complete(_)
        ));
        assert_eq!(recovered.blocks.len(), 2);
        assert_eq!(recovered.blocks[0].payload, first);
        assert_eq!(recovered.blocks[1].payload, second);
        assert_eq!(recovered.blocks[0].host_receipt_unix_ns, 1_000);
        assert_eq!(recovered.blocks[1].host_receipt_monotonic_ns, 20);
        let recording = &stats.lock().unwrap().recording;
        assert!(recording.raw.finalized);
        assert_eq!(recording.raw.outcome, wire::RecordingOutcome::Completed);
        assert_eq!(recording.raw.blocks_admitted, 2);
        assert_eq!(recording.phase(), wire::RecordingPhase::Completed);
    }

    #[test]
    fn raw_admission_failure_is_visible_and_never_claims_completion() {
        let overflow = native_raw_admission_failure(AdmissionError::Incomplete(
            IncompleteReason::PoolExhausted { slots: 4 },
        ));
        assert_eq!(overflow.kind(), NativeRawAdmissionFailureKind::Overflow);
        let failure = native_raw_admission_failure(AdmissionError::Closed);
        assert_eq!(failure.kind(), NativeRawAdmissionFailureKind::Failure);

        let scratch = ScratchDirectory::new();
        let path = scratch.path().join("trial.mcap");
        let (raw_path, spec) = raw_evt3_spec(RawEvidenceInput {
            recording_path: &path,
            info: &raw_test_info(),
            model: &CameraModelId::new("prophesee_evk4"),
            configuration: &raw_test_configuration(),
            sensor_clock_start: None,
        })
        .unwrap();
        let writer = RawEvt3Writer::create(&raw_path, spec, RawEvt3PoolConfig::default()).unwrap();
        let receipt = {
            writer.cancel();
            writer.finish()
        };
        assert!(matches!(
            receipt.outcome,
            RawEvt3Outcome::Incomplete(IncompleteReason::Cancelled)
        ));
        let report = RawStopReport {
            path: raw_path,
            sink_detached: true,
            telemetry: NativeRawSinkTelemetry {
                raw_blocks_admitted: 0,
                raw_bytes_admitted: 0,
                raw_admission_failures: 1,
            },
            admission_failure: Some(NativeRawAdmissionFailure::overflow(
                "raw EVT3 block pool with 4 slots was exhausted",
            )),
            abort_reason: None,
            receipt: Some(receipt),
        };
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = Arc::new(OutputBus::default());
        let message = apply_raw_stop(&report, &stats, &bus).expect("raw admission failure");
        assert!(message.contains("admission overflow"));
        assert!(message.contains("pool with 4 slots"));
        {
            let recording = &stats.lock().unwrap().recording;
            assert!(!recording.raw.finalized);
            assert_eq!(
                recording.raw.outcome,
                wire::RecordingOutcome::FailedIncomplete
            );
            assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
            assert!(recording.raw.error.as_deref().is_some_and(|error| {
                error.contains("admission overflow") && error.contains("pool with 4 slots")
            }));
        }
        let queue = RecorderQueue::new();
        request_derived_recording_stop(Some(&message), &queue, &bus);
        let queued = queue.state.lock().unwrap();
        assert!(matches!(
            queued.items.front(),
            Some(RecorderInput::Abort(reason)) if reason == &message
        ));
        assert_eq!(queued.pending_control_operations, 1);
    }

    #[test]
    fn raw_finalize_failure_is_trial_critical_while_derived_mcap_failure_is_not() {
        let derived_only = recording_finish(
            RawTrialState::Complete,
            wire::RecordingOutcome::Completed,
            None,
            None,
            Some("MCAP finalization failed"),
        );
        assert_eq!(
            derived_only,
            RecordingFinish::Finalized {
                derived_error: Some("MCAP finalization failed".into()),
            }
        );
        assert!(derived_only.derived_failure());
        assert!(derived_only.failure_report().is_none());

        let raw_failure = recording_finish(
            RawTrialState::Incomplete,
            wire::RecordingOutcome::FailedIncomplete,
            Some("raw EVT3 evidence is incomplete: pool exhausted"),
            Some("MCAP finalization failed"),
            None,
        );
        assert!(!raw_failure.derived_failure());
        let report = raw_failure.failure_report().expect("trial failure");
        assert!(report.contains("pool exhausted"));
        assert!(report.contains("MCAP finalization failed"));
        let mut recording = RecordingStats::default();
        recording.raw.path = Some("trial.evt3".into());
        recording.raw.outcome = wire::RecordingOutcome::FailedIncomplete;
        recording.raw.error = Some("raw EVT3 evidence is incomplete: pool exhausted".into());
        raw_failure.apply(&mut recording);
        assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
        assert_eq!(
            recording.outcome(),
            wire::RecordingOutcome::FailedIncomplete
        );
        assert!(!recording.finalized());
        assert!(
            recording
                .error
                .as_deref()
                .is_some_and(|error| error.contains("MCAP finalization failed"))
        );

        let legacy = recording_finish(
            RawTrialState::Absent,
            wire::RecordingOutcome::Unknown,
            None,
            None,
            Some("writer failed"),
        );
        assert_eq!(legacy.failure_report(), Some("writer failed"));
        assert!(!legacy.derived_failure());
        let mut recording = RecordingStats::default();
        legacy.apply(&mut recording);
        assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
        assert_eq!(
            recording.outcome(),
            wire::RecordingOutcome::FailedIncomplete
        );
        assert!(!recording.finalized());
    }

    #[test]
    fn diagnostics_report_raw_evidence_separately_from_derived_event_output() {
        let mut stats = StreamStats::default();
        stats.recording.path = Some("/scratch/trial.mcap".into());
        stats.recording.raw = RawRecordingStats {
            path: Some("/scratch/trial.evt3".into()),
            bytes_written: 4_096,
            blocks_admitted: 3,
            blocks_written: 3,
            finalized: true,
            outcome: wire::RecordingOutcome::Completed,
            error: None,
        };
        stats.recording.derived = DerivedMcapStats {
            phase: DerivedMcapPhase::Complete,
            path: Some("/scratch/trial.mcap".into()),
            events_written: 1_234,
            triggers_written: 4,
            bytes_written: 7_000,
            ..DerivedMcapStats::default()
        };
        stats.recording.project_lifecycle();
        stats.recording.error = Some("MCAP writer failed".into());
        let packet = diagnostics_packet(&stats, 0, 1, 1);
        let recording = packet_envelope(&packet)
            .payload_as_diagnostics()
            .unwrap()
            .recording()
            .unwrap();
        assert_eq!(recording.path(), Some("/scratch/trial.mcap"));
        assert_eq!(recording.bytes_written(), 7_000);
        assert!(recording.finalized());
        assert_eq!(recording.outcome(), wire::RecordingOutcome::Completed);
        let raw = recording.raw_evidence().unwrap();
        assert_eq!(raw.phase(), wire::RawEvidencePhase::Complete);
        assert_eq!(raw.path(), Some("/scratch/trial.evt3"));
        assert_eq!(raw.bytes_written(), 4_096);
        assert!(raw.finalized());
        let derived = recording.derived_mcap().unwrap();
        assert_eq!(derived.phase(), wire::DerivedMcapPhase::Complete);
        assert_eq!(derived.path(), Some("/scratch/trial.mcap"));
        assert_eq!(derived.events_written(), 1_234);
        assert_eq!(derived.triggers_written(), 4);
        assert_eq!(derived.bytes_written(), 7_000);
        assert!(derived.finalized());
        assert!(
            recording
                .error()
                .is_some_and(|error| error.contains("derived event MCAP: MCAP writer failed"))
        );
    }

    #[test]
    fn completed_hot_pixel_baseline_is_not_reused_after_apply_or_reopen() {
        let mut evidence = HotPixelEvidenceState::new();
        assert!(matches!(
            evidence.recording_evidence(),
            HotPixelRecordingEvidence::Unavailable("no_completed_baseline")
        ));
        evidence.record(hot_pixel_evidence_fixture());
        let available =
            recording_configuration_snapshot(None, None, evidence.recording_evidence()).unwrap();
        let metadata: BTreeMap<_, _> = available.metadata.iter().cloned().collect();
        assert_eq!(metadata["hot_pixel_baseline_status"], "COMPLETED");
        for (invalidation, reason) in [
            (
                HotPixelEvidenceState::invalidate_for_mask_apply as fn(&mut HotPixelEvidenceState),
                "invalidated_by_mask_apply",
            ),
            (
                HotPixelEvidenceState::invalidate_for_camera_reopen
                    as fn(&mut HotPixelEvidenceState),
                "invalidated_by_camera_reopen",
            ),
        ] {
            evidence.record(hot_pixel_evidence_fixture());
            invalidation(&mut evidence);
            assert!(matches!(
                evidence.recording_evidence(),
                HotPixelRecordingEvidence::Unavailable(current) if current == reason
            ));
            let snapshot =
                recording_configuration_snapshot(None, None, evidence.recording_evidence())
                    .unwrap();
            let metadata: BTreeMap<_, _> = snapshot.metadata.iter().cloned().collect();
            assert_eq!(metadata["hot_pixel_baseline_status"], "unavailable");
            assert_eq!(metadata["hot_pixel_baseline_missing_reason"], reason);
            assert_eq!(metadata["hot_pixel_baseline_mask_words"], "unavailable");
            assert_eq!(metadata["hot_pixel_baseline_top_candidates"], "unavailable");
        }
    }

    fn write_hot_pixel_evidence_mcap(
        path: &Path,
        evidence: Option<&HotPixelBaselineEvidence>,
    ) -> prophesee_events::provenance::RecordingInspection {
        let info = NativeDeviceInfo {
            name: "synthetic-hot-pixel-evidence".into(),
            serial: "hot-pixel-evidence-test".into(),
            width: 32,
            height: 24,
        };
        let mut configuration = recording_configuration_snapshot(
            None,
            None,
            match evidence {
                Some(evidence) => HotPixelRecordingEvidence::Available(evidence),
                None => NO_HOT_PIXEL_EVIDENCE,
            },
        )
        .expect("recording snapshot");
        configuration
            .metadata
            .push(("source_kind".into(), "synthetic".into()));
        assert!(configuration.metadata.len() <= 32);
        let mut recorder = NativeRecorder::start(path, &info, Some(&configuration))
            .expect("start native recording");
        recorder
            .submit(Arc::new(NativeBatch {
                events: vec![native_stream_types::NativeEvent {
                    t_us: 1,
                    x: 1,
                    y: 1,
                    on: true,
                }],
                triggers: Vec::new(),
                sensor_clock_us: 1,
                received_at: Instant::now(),
                health: None,
            }))
            .expect("submit recording batch");
        let receipt = recorder.finish().expect("finalize native recording");
        assert_eq!(receipt.events_written, 1);
        prophesee_events::provenance::inspect(path, &AtomicBool::new(false))
            .expect("read back provenance")
    }

    #[test]
    fn real_mcap_recording_configuration_preserves_hot_pixel_baseline_evidence() {
        let scratch = ScratchDirectory::new();
        let path = scratch.path().join("hot-pixel-evidence.mcap");
        let evidence = hot_pixel_evidence_fixture();
        let state = configuration_state_fixture();
        let with_state = recording_configuration_snapshot(
            Some(&state),
            None,
            HotPixelRecordingEvidence::Available(&evidence),
        )
        .unwrap();
        assert!(with_state.metadata.len() <= 32);
        assert!(
            with_state
                .metadata
                .iter()
                .any(|(key, value)| key == "hot_pixel_baseline_status" && value == "COMPLETED")
        );
        let inspection = write_hot_pixel_evidence_mcap(&path, Some(&evidence));
        assert_eq!(
            inspection.completion,
            prophesee_events::provenance::CompletionClassification::Verified
        );
        assert_eq!(inspection.event_count, 1);
        let metadata = inspection
            .configuration_metadata
            .expect("recording configuration metadata");
        assert_eq!(metadata["hot_pixel_baseline_status"], "COMPLETED");
        assert_eq!(
            metadata["hot_pixel_baseline_missing_reason"],
            "not_applicable"
        );
        assert_eq!(metadata["hot_pixel_baseline_generation"], "7");
        assert_eq!(metadata["hot_pixel_baseline_sensor_width"], "320");
        assert_eq!(metadata["hot_pixel_baseline_sensor_height"], "240");
        assert_eq!(metadata["hot_pixel_baseline_window_us"], "2000000");
        assert_eq!(metadata["hot_pixel_baseline_sampled_events"], "5000");
        assert_eq!(metadata["hot_pixel_baseline_median_rate_hz"], "2.500000");
        assert_eq!(
            metadata["hot_pixel_baseline_threshold_rate_hz"],
            "250.000000"
        );
        assert_eq!(metadata["hot_pixel_baseline_candidate_count"], "2");
        assert_eq!(metadata["hot_pixel_baseline_overflow_count"], "3");
        assert_eq!(
            metadata["hot_pixel_baseline_mask_profile"],
            "support=supported,width=320,height=240,maximum_entries=32,code_bits=17,word_count=9,word_bits=64,encoding=row_major_code,index_offset=1"
        );
        assert_eq!(
            metadata["hot_pixel_baseline_detection_profile"],
            "median_multiplier=25,minimum_events=2,candidate_limit=5,baseline_window_us=2000000"
        );
        assert_eq!(
            metadata["hot_pixel_baseline_top_candidates"],
            "1,3,2,1200,600.000000;2,4,1,42,21.000000"
        );
        let words = metadata["hot_pixel_baseline_mask_words"]
            .split(',')
            .map(|word| u64::from_str_radix(word, 16).expect("mask word hex"))
            .collect::<Vec<_>>();
        assert_eq!(words.len(), ALTERNATE_TEST_PIXEL_MASK_PROFILE.word_count);
        assert_eq!(words[0], 644 | (325 << 17));
        assert!(words[1..].iter().all(|word| *word == 0));
    }

    #[test]
    fn real_mcap_without_a_report_records_explicit_unavailable_evidence() {
        let scratch = ScratchDirectory::new();
        let path = scratch.path().join("hot-pixel-evidence-unavailable.mcap");
        let inspection = write_hot_pixel_evidence_mcap(&path, None);
        assert_eq!(
            inspection.completion,
            prophesee_events::provenance::CompletionClassification::Verified
        );
        let metadata = inspection
            .configuration_metadata
            .expect("recording configuration metadata");
        assert_eq!(metadata["hot_pixel_baseline_status"], "unavailable");
        assert_eq!(
            metadata["hot_pixel_baseline_missing_reason"],
            "no_completed_baseline"
        );
        for key in [
            "hot_pixel_baseline_generation",
            "hot_pixel_baseline_sensor_width",
            "hot_pixel_baseline_sensor_height",
            "hot_pixel_baseline_window_us",
            "hot_pixel_baseline_sampled_events",
            "hot_pixel_baseline_median_rate_hz",
            "hot_pixel_baseline_threshold_rate_hz",
            "hot_pixel_baseline_candidate_count",
            "hot_pixel_baseline_overflow_count",
            "hot_pixel_baseline_mask_profile",
            "hot_pixel_baseline_detection_profile",
            "hot_pixel_baseline_mask_words",
            "hot_pixel_baseline_top_candidates",
        ] {
            assert_eq!(metadata[key], "unavailable", "{key} fabricated a value");
            assert_ne!(metadata[key], "0");
        }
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
        assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
        assert_eq!(recording.error.as_deref(), Some(failure.as_str()));
        assert!(!recording.finalized());
        assert!(recorder.is_none());
        assert_eq!(recording.path.as_deref(), path.to_str());
        assert_eq!(
            recording.derived.bytes_written,
            std::fs::metadata(&path).unwrap().len()
        );
        assert!(recording.derived.bytes_written > 0);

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

    #[test]
    fn driver_call_returned_blocks_recording_until_a_fresh_applied_shadow_exists() {
        let pending = pending_configuration_fixture();
        let returned =
            native_configuration::driver_call_returned_state(pending.requested, &pending.previous);
        let queue = RecorderQueue::new();
        let path = PathBuf::from("synthetic-boundary-fixture.mcap");
        assert!(
            queue_recording_start(&queue, &path, &None, Some(&returned), None, false)
                .unwrap_err()
                .contains("configured camera reopen")
        );
        assert!(queue.state.lock().unwrap().items.is_empty());
        let mut reopened = returned.clone();
        reopened.session_generation += 1;
        reopened.request_id = 1;
        reopened.acknowledged_request_id = 1;
        reopened.recording.session_generation = reopened.session_generation;
        reopened.current = Some(reopened.requested.clone());
        reopened.applied = Some(reopened.requested.clone());
        reopened.apply_status = wire::ApplyStatus::AppliedUnverified;
        assert!(queue_recording_start(&queue, &path, &None, Some(&reopened), None, false).is_ok());
        assert_eq!(reopened.readback_mode, wire::ReadbackMode::Unavailable);
    }

    #[test]
    fn asynchronous_last_batch_failure_wakes_the_bridge_without_another_command() {
        let scratch = ScratchDirectory::new();
        let queue = Arc::new(RecorderQueue::new());
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = Arc::new(OutputBus::default());
        queue
            .push_control(unavailable_recording_start(
                scratch.path().join("invalid-synthetic.mcap"),
            ))
            .unwrap();
        queue
            .push_batch(Arc::new(NativeBatch {
                events: vec![native_stream_types::NativeEvent {
                    t_us: 1,
                    x: 8,
                    y: 0,
                    on: true,
                }],
                triggers: Vec::new(),
                sensor_clock_us: 1,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        let worker = {
            let queue = Arc::clone(&queue);
            let stats = Arc::clone(&stats);
            let bus = Arc::clone(&bus);
            thread::spawn(move || {
                recorder_worker(
                    NativeDeviceInfo {
                        name: "synthetic-last-batch-failure".into(),
                        serial: "no-camera".into(),
                        width: 8,
                        height: 8,
                    },
                    queue,
                    stats,
                    bus,
                )
            })
        };
        let state = bus.state.lock().unwrap();
        let (state, timeout) = bus
            .changed
            .wait_timeout_while(state, Duration::from_secs(5), |state| {
                matches!(state.recording_failure, FailurePublication::None)
            })
            .unwrap();
        assert!(
            !timeout.timed_out(),
            "asynchronous writer failure must wake the idle bridge"
        );
        drop(state);
        assert_eq!(
            stats.lock().unwrap().recording.phase(),
            wire::RecordingPhase::Failed
        );
        assert!(
            queue
                .admission_failure()
                .unwrap()
                .contains("exceeds device geometry")
        );
        queue.close_for_shutdown(None);
        worker.join().unwrap();
        assert_eq!(stats.lock().unwrap().recording.derived.queue_bytes, 0);
        assert!(!stats.lock().unwrap().recording.finalized());
    }

    #[test]
    fn output_error_unwinds_through_worker_cleanup_and_finalizes_an_incomplete_record() {
        fn saturated_output(workers: CaptureWorkers, bus: &OutputBus) -> Result<(), String> {
            let _workers = workers;
            bus.publish_critical(vec![0])?;
            Ok(())
        }
        let scratch = ScratchDirectory::new();
        let path = scratch.path().join("output-failure-synthetic.mcap");
        let queue = Arc::new(RecorderQueue::new());
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = Arc::new(OutputBus::default());
        let info = NativeDeviceInfo {
            name: "synthetic-output-failure".into(),
            serial: "no-camera".into(),
            width: 32,
            height: 24,
        };
        for _ in 0..OUTPUT_CONTROL_LIMIT {
            bus.publish_critical(ready_packet(&info, 0)).unwrap();
        }
        queue
            .push_control(unavailable_recording_start(path.clone()))
            .unwrap();
        queue.push_batch(oversized_for_queue_batch(100)).unwrap();
        let preview_input = Arc::new(LatestSlot::<PreviewInput>::new());
        let preview_finished = Arc::new(AtomicBool::new(false));
        let preview = {
            let input = Arc::clone(&preview_input);
            let finished = Arc::clone(&preview_finished);
            thread::spawn(move || {
                while input.wait_take().is_some() {}
                finished.store(true, Ordering::Release);
            })
        };
        let recording = {
            let queue = Arc::clone(&queue);
            let stats = Arc::clone(&stats);
            let bus = Arc::clone(&bus);
            thread::spawn(move || recorder_worker(info, queue, stats, bus))
        };
        let workers = CaptureWorkers {
            preview_input,
            recording_input: Arc::clone(&queue),
            preview: Some(preview),
            recording: Some(recording),
        };
        assert!(
            saturated_output(workers, &bus)
                .unwrap_err()
                .contains("queue is full")
        );
        assert!(preview_finished.load(Ordering::Acquire));
        let recording = stats.lock().unwrap().recording.clone();
        assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
        assert!(!recording.finalized());
        assert_eq!(
            recording.derived.events_written,
            MAX_NATIVE_BATCH_EVENTS as u64
        );
        assert_eq!(recording.derived.queue_bytes, 0);
        assert_eq!(
            recording.derived.bytes_written,
            std::fs::metadata(&path).unwrap().len()
        );
        assert!(
            std::fs::read(path)
                .unwrap()
                .windows(b"completion.pcapmsg".len())
                .any(|window| window == b"completion.pcapmsg")
        );
        assert_eq!(
            queue.state.lock().unwrap().lifecycle,
            QueueLifecycle::Closed
        );
    }

    #[test]
    fn camera_wake_and_terminal_bridge_preserves_exact_mcap_payloads_and_failure() {
        use native_stream_types::{NativeEvent, NativeTrigger};

        for failure in [
            None,
            Some(NativeAcquisitionError::TransportOverflow),
            Some(NativeAcquisitionError::PacketUnaligned { length: 3 }),
        ] {
            let scratch = ScratchDirectory::new();
            let path = scratch.path().join("camera-outcomes-synthetic.mcap");
            let queue = Arc::new(RecorderQueue::new());
            let stats = Arc::new(Mutex::new(StreamStats::default()));
            let bus = Arc::new(OutputBus::default());
            let preview_slot = Arc::new(LatestSlot::new());
            let settings = PreviewSettings {
                accumulation_ms: 20,
                target_fps: 120,
                paused: false,
                generation: 1,
                display_mode: wire::DisplayMode::Manual,
                display_preset: wire::DisplayPreset::Balanced,
            };
            queue
                .push_control(RecorderInput::Start(
                    path.clone(),
                    NativeRecordingConfiguration {
                        attachments: Vec::new(),
                        metadata: vec![(
                            native_recording::SOURCE_KIND_METADATA_KEY.into(),
                            "synthetic".into(),
                        )],
                    },
                ))
                .unwrap();
            let mut recording_requested = true;
            let mut last_diagnostic_clock_us = 0;
            let mut hot_pixel_detector =
                Some(HotPixelDetector::new(native_stream_types::EVK4_HOT_PIXEL_PROFILE).unwrap());
            let mut router = CameraReadRouter {
                stats: &stats,
                bus: &bus,
                preview_slot: &preview_slot,
                preview_settings: &settings,
                rerun: None,
                recorder_queue: &queue,
                recording_requested: &mut recording_requested,
                last_diagnostic_clock_us: &mut last_diagnostic_clock_us,
                hot_pixel: &mut hot_pixel_detector,
            };
            for batch in [
                NativeBatch {
                    events: vec![NativeEvent {
                        t_us: 100,
                        x: 1279,
                        y: 719,
                        on: true,
                    }],
                    triggers: vec![NativeTrigger {
                        t_us: 101,
                        id: 3,
                        rising: false,
                    }],
                    sensor_clock_us: 101,
                    received_at: Instant::now(),
                    health: None,
                },
                NativeBatch {
                    events: vec![
                        NativeEvent {
                            t_us: u64::from(u32::MAX) + 103,
                            x: 17,
                            y: 23,
                            on: false,
                        },
                        NativeEvent {
                            t_us: u64::MAX - 2,
                            x: 1278,
                            y: 718,
                            on: true,
                        },
                    ],
                    triggers: vec![NativeTrigger {
                        t_us: u64::MAX - 1,
                        id: 7,
                        rising: true,
                    }],
                    sensor_clock_us: u64::MAX - 1,
                    received_at: Instant::now(),
                    health: None,
                },
            ] {
                assert_eq!(
                    router.route(Ok(NativeCameraRead::Wake)).unwrap(),
                    CameraReadProgress::Continue
                );
                assert_eq!(
                    router
                        .route(Ok(NativeCameraRead::Batch(Arc::new(batch))))
                        .unwrap(),
                    CameraReadProgress::Continue
                );
            }
            assert_eq!(
                router.route(Ok(NativeCameraRead::Wake)).unwrap(),
                CameraReadProgress::Continue
            );
            let (terminal_error, terminal_category) = match &failure {
                Some(error) => {
                    let observed = router.route(Err(error.clone())).unwrap_err();
                    assert_eq!(observed.category, error.category());
                    assert_eq!(observed.message, format!("camera read failed: {error}"));
                    (Some(observed.message), Some(observed.category))
                }
                None => {
                    assert_eq!(
                        router.route(Ok(NativeCameraRead::Finished)).unwrap(),
                        CameraReadProgress::Finished
                    );
                    (None, None)
                }
            };
            assert_eq!(
                terminal_category,
                failure.as_ref().map(NativeAcquisitionError::category)
            );
            assert!(recording_requested);
            assert_eq!(stats.lock().unwrap().acquisition.total_events, 3);
            let recording = {
                let queue = Arc::clone(&queue);
                let stats = Arc::clone(&stats);
                let bus = Arc::clone(&bus);
                thread::spawn(move || {
                    recorder_worker(
                        NativeDeviceInfo {
                            name: "synthetic-camera-outcomes".into(),
                            serial: "no-camera".into(),
                            width: 1280,
                            height: 720,
                        },
                        queue,
                        stats,
                        bus,
                    )
                })
            };
            let mut workers = CaptureWorkers {
                preview_input: preview_slot,
                recording_input: Arc::clone(&queue),
                preview: None,
                recording: Some(recording),
            };
            workers.finish(terminal_error.clone()).unwrap();
            let recording = stats.lock().unwrap().recording.clone();
            assert_eq!(recording.derived.events_written, 3);
            assert_eq!(recording.derived.triggers_written, 2);
            assert_eq!(recording.derived.queue_bytes, 0);
            assert_eq!(
                recording.derived.bytes_written,
                std::fs::metadata(&path).unwrap().len()
            );
            assert_eq!(recording.finalized(), failure.is_none());
            assert_eq!(
                recording.phase(),
                if failure.is_some() {
                    wire::RecordingPhase::Failed
                } else {
                    wire::RecordingPhase::Completed
                }
            );
            assert_eq!(recording.error, terminal_error);
            let diagnostics =
                diagnostics_packet(&stats.lock().unwrap(), queue.pending_bytes(), 1, 1);
            let envelope = wire::size_prefixed_root_as_envelope(&diagnostics).unwrap();
            let diagnostic_recording = envelope
                .payload_as_diagnostics()
                .unwrap()
                .recording()
                .unwrap();
            assert_eq!(diagnostic_recording.finalized(), failure.is_none());
            assert_eq!(diagnostic_recording.phase(), recording.phase());
            verify_camera_outcome_readback(&path, terminal_error.as_deref().unwrap_or(""));
        }
    }

    fn verify_camera_outcome_readback(path: &Path, expected_error: &str) {
        let bytes = std::fs::read(path).expect("read camera outcome MCAP");
        let summary = mcap::Summary::read(&bytes)
            .expect("read camera outcome summary")
            .expect("camera outcome summary");
        let mut events = Vec::new();
        let mut triggers = Vec::new();
        for message in mcap::MessageStream::new(&bytes).expect("open camera outcome messages") {
            let message = message.expect("read camera outcome message");
            match message.channel.topic.as_str() {
                "/events" => {
                    let data = message.data.as_ref();
                    let base = u64::from_le_bytes(data[8..16].try_into().unwrap());
                    for record in data[16..].as_chunks::<10>().0 {
                        events.push((
                            base + u64::from(u32::from_le_bytes(record[..4].try_into().unwrap())),
                            u16::from_le_bytes(record[4..6].try_into().unwrap()),
                            u16::from_le_bytes(record[6..8].try_into().unwrap()),
                            record[8] != 0,
                        ));
                    }
                }
                "/triggers" => {
                    let data = message.data.as_ref();
                    for record in data[8..].as_chunks::<10>().0 {
                        triggers.push((
                            u64::from_le_bytes(record[..8].try_into().unwrap()),
                            record[8],
                            record[9] != 0,
                        ));
                    }
                }
                _ => {}
            }
        }
        assert_eq!(
            events,
            vec![
                (100, 1_279, 719, true),
                (u64::from(u32::MAX) + 103, 17, 23, false),
                (u64::MAX - 2, 1_278, 718, true),
            ]
        );
        assert_eq!(triggers, vec![(101, 3, false), (u64::MAX - 1, 7, true)]);
        let completion = summary
            .attachment_indexes
            .iter()
            .find(|index| index.name == "completion.pcapmsg")
            .expect("camera outcome completion attachment");
        let attachment =
            mcap::read::attachment(&bytes, completion).expect("read camera outcome attachment");
        assert_eq!(attachment.media_type, "application/x-flatbuffers");
        let envelope = wire::size_prefixed_root_as_envelope(attachment.data.as_ref())
            .expect("decode camera outcome completion");
        let finished = envelope
            .payload_as_session_finished()
            .expect("camera outcome session finished payload");
        assert_eq!(finished.total_events(), 3);
        assert_eq!(
            finished.error(),
            (!expected_error.is_empty()).then_some(expected_error)
        );
        if !expected_error.is_empty() {
            let error = prophesee_events::provenance::inspect(
                path,
                &std::sync::atomic::AtomicBool::new(false),
            )
            .expect_err("failed acquisition was accepted as complete");
            assert!(
                error.to_string().to_lowercase().contains("incomplete"),
                "{error}"
            );
        }
    }

    #[test]
    fn sigint_notifications_wake_an_idle_owner() {
        INTERRUPTED.store(false, Ordering::Release);
        let interrupts = InterruptNotifications::new().unwrap();
        let (sender, receiver) = mpsc::sync_channel(1);
        interrupts.set_wake(Arc::new(move || {
            let _ = sender.try_send(());
        }));
        let worker = interrupts.worker.as_ref().unwrap();
        assert_eq!(
            unsafe { libc::pthread_kill(worker.as_pthread_t(), libc::SIGINT) },
            0
        );
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("SIGINT wakes the idle owner");
        assert!(INTERRUPTED.swap(false, Ordering::AcqRel));
        drop(interrupts);
    }

    #[test]
    fn a_non_draining_protocol_pipe_fails_within_its_write_deadline() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let mut descriptors = [-1; 2];
        assert_eq!(unsafe { libc::pipe(descriptors.as_mut_ptr()) }, 0);
        let _reader = unsafe { OwnedFd::from_raw_fd(descriptors[0]) };
        let writer = unsafe { OwnedFd::from_raw_fd(descriptors[1]) };
        unix_lifecycle::set_nonblocking(writer.as_raw_fd()).unwrap();
        let payload = vec![0u8; 64 * 1024];
        loop {
            let written =
                unsafe { libc::write(writer.as_raw_fd(), payload.as_ptr().cast(), payload.len()) };
            if written < 0 {
                assert_eq!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock);
                break;
            }
        }
        let error = write_output_packet(
            writer.as_raw_fd(),
            &[1],
            &OutputBus::default(),
            Duration::from_millis(10),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn display_acknowledgement_waits_for_actual_preview_settings_application() {
        let input = Arc::new(LatestSlot::new());
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = Arc::new(OutputBus::default());
        let (sender, receiver) = mpsc::sync_channel(8);
        bus.set_wake(Arc::new(move || {
            let _ = sender.try_send(());
        }));
        let mut previous = configuration_state_fixture();
        previous.visualization.accumulation_ms = 10;
        let mut requested = previous.clone();
        requested.request_id += 1;
        requested.visualization.accumulation_ms = 25;
        requested.visualization.target_fps = 15;
        let mut pending = Some(PendingDisplayConfiguration {
            generation: 1,
            requested: requested.clone(),
            previous: previous.clone(),
        });
        let mut current = Some(native_configuration::pending_state(requested, &previous));
        reconcile_display_configuration(&mut pending, &mut current, &stats, &bus).unwrap();
        assert!(pending.is_some());
        assert!(bus.state.lock().unwrap().critical.is_empty());
        let worker = {
            let input = Arc::clone(&input);
            let stats = Arc::clone(&stats);
            let bus = Arc::clone(&bus);
            thread::spawn(move || preview_worker(input, (8, 8), 10, 120, stats, bus))
        };
        assert!(
            input
                .publish(PreviewInput {
                    batch: None,
                    settings: PreviewSettings {
                        accumulation_ms: 25,
                        target_fps: 15,
                        paused: false,
                        generation: 1,
                        display_mode: wire::DisplayMode::Manual,
                        display_preset: wire::DisplayPreset::Balanced,
                    }
                })
                .is_ok()
        );
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("preview settings wake the owner only after application");
        reconcile_display_configuration(&mut pending, &mut current, &stats, &bus).unwrap();
        assert!(pending.is_none());
        let response =
            configuration::decode_configuration_state(&next_packet(&bus), Some(73), Some(1), None)
                .unwrap();
        assert_eq!(response.apply_status, wire::ApplyStatus::AppliedUnverified);
        assert_eq!(response.visualization.accumulation_ms, 25);
        assert_eq!(stats.lock().unwrap().preview.accumulation_ms, 25);
        assert_eq!(stats.lock().unwrap().preview.applied_generation, 1);
        input.close();
        worker.join().unwrap();
    }

    #[test]
    fn display_cadence_uses_publication_time_and_never_catches_up_in_a_burst() {
        let start = Instant::now();
        let mut cadence = DisplayCadence::new(30, start);
        assert!(cadence.is_due(start));
        assert_eq!(cadence.published(start), 0.0);
        assert!(!cadence.is_due(start + Duration::from_millis(1)));
        let delayed = start + Duration::from_millis(100);
        assert!(cadence.is_due(delayed));
        assert!((cadence.published(delayed) - 10.0).abs() < 0.001);
        assert!(!cadence.is_due(delayed + Duration::from_millis(1)));
        cadence.set_target_fps(15, delayed);
        assert!(!cadence.is_due(delayed + Duration::from_millis(60)));
        assert!(cadence.is_due(delayed + Duration::from_millis(67)));
    }

    #[test]
    fn camera_arguments_use_the_supplied_display_rate_up_to_240() {
        let arguments = |values: &[&str]| {
            values
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>()
                .into_iter()
        };
        let defaults = parse_argument_list(arguments(&["camera-isolated"])).unwrap();
        assert_eq!(defaults.preview_fps, 120);
        assert_eq!(defaults.accumulation_ms, 50);
        let supplied = parse_argument_list(arguments(&[
            "camera-isolated",
            "--accumulation-ms",
            "25",
            "--preview-fps",
            "240",
        ]))
        .unwrap();
        assert_eq!(supplied.accumulation_ms, 25);
        assert_eq!(supplied.preview_fps, 240);
        assert!(
            parse_argument_list(arguments(&["camera-isolated", "--preview-fps", "241"])).is_err()
        );
        assert!(
            parse_argument_list(arguments(&["camera-isolated", "--preview-fps", "0"])).is_err()
        );
        assert!(
            parse_argument_list(arguments(&["camera-isolated", "--preview-fps", "30"]))
                .unwrap()
                .preview_fps
                == 30
        );
    }

    #[test]
    fn recording_destinations_require_mcap_and_reserve_sibling_evt3() {
        let scratch = ScratchDirectory::new();
        let mcap = scratch.path().join("trial.mcap");
        assert!(recording_destination_available(&mcap).is_ok());
        assert!(
            recording_destination_available(&scratch.path().join("trial.evt3")).is_err(),
            "raw evidence extension must not be a recording destination"
        );
        assert!(
            recording_destination_available(&scratch.path().join("trial.bin")).is_err(),
            "unplayable recording destinations must be rejected"
        );
        assert_eq!(
            raw_evidence_path(&mcap).unwrap(),
            scratch.path().join("trial.evt3")
        );
        let upper = scratch.path().join("TRIAL.MCAP");
        assert!(recording_destination_available(&upper).is_ok());
        assert_eq!(
            raw_evidence_path(&upper).unwrap(),
            scratch.path().join("TRIAL.evt3")
        );
    }

    fn write_complete_raw_fixture(destination: &std::path::Path) -> (PathBuf, RawEvt3Receipt) {
        let (raw_path, spec) = raw_evt3_spec(RawEvidenceInput {
            recording_path: destination,
            info: &raw_test_info(),
            model: &CameraModelId::new("prophesee_evk4"),
            configuration: &raw_test_configuration(),
            sensor_clock_start: None,
        })
        .unwrap();
        let writer = RawEvt3Writer::create(&raw_path, spec, RawEvt3PoolConfig::default()).unwrap();
        let payload: Vec<u8> = [0x6005u16, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500]
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();
        writer
            .admit_block(
                native_raw_evt3::HostReceipt {
                    unix_ns: 1_000,
                    monotonic_ns: 2_000,
                },
                &payload,
            )
            .unwrap();
        let receipt = writer.finish();
        (raw_path, receipt)
    }

    #[test]
    fn complete_raw_evidence_recovers_a_failed_live_mcap_losslessly() {
        let scratch = ScratchDirectory::new();
        let destination = scratch.path().join("trial.mcap");
        let (raw_path, receipt) = write_complete_raw_fixture(&destination);
        assert!(matches!(receipt.outcome, RawEvt3Outcome::Complete(_)));
        let raw_before = std::fs::read(&raw_path).unwrap();

        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = Arc::new(OutputBus::default());
        {
            let mut stats = stats.lock().unwrap();
            stats.recording.path = Some(destination.to_string_lossy().into_owned());
            stats.recording.raw = RawRecordingStats {
                path: Some(raw_path.to_string_lossy().into_owned()),
                bytes_written: receipt.file_bytes_written,
                blocks_written: receipt.blocks_written,
                blocks_admitted: 1,
                finalized: true,
                outcome: wire::RecordingOutcome::Completed,
                error: None,
            };
            stats
                .recording
                .derived
                .live_unavailable("live MCAP admission overflow".into());
            stats.recording.project_lifecycle();
        }

        complete_derived_recovery(&stats, &bus);

        let recording = stats.lock().unwrap().recording.clone();
        assert_eq!(recording.phase(), wire::RecordingPhase::Completed);
        assert_eq!(recording.outcome(), wire::RecordingOutcome::Completed);
        assert!(recording.finalized());
        assert_eq!(recording.derived.phase, DerivedMcapPhase::Complete);
        assert_eq!(recording.derived.events_written, 2);
        assert_eq!(recording.derived.triggers_written, 2);
        assert_eq!(recording.derived.live_failures, 1);
        assert_eq!(recording.derived.admission_failures, 1);
        assert_eq!(recording.derived.recovery_attempts, 1);
        assert!(recording.derived.error.is_none());
        assert_eq!(
            recording.derived.bytes_written,
            std::fs::metadata(&destination).unwrap().len()
        );
        assert_eq!(std::fs::read(&raw_path).unwrap(), raw_before);
        let raw_size = std::fs::metadata(&raw_path).unwrap().len();
        let recovered = native_raw_evt3::RecoveredRecording::read(&raw_path).unwrap();
        assert!(matches!(
            recovered.outcome,
            native_raw_evt3::RecoveryOutcome::Complete(_)
        ));

        complete_derived_recovery(&stats, &bus);
        let repeated = stats.lock().unwrap().recording.clone();
        assert_eq!(repeated.derived.phase, DerivedMcapPhase::Complete);
        assert_eq!(repeated.derived.recovery_attempts, 1);
        assert_eq!(std::fs::metadata(&raw_path).unwrap().len(), raw_size);
    }

    #[test]
    fn recovery_refuses_a_non_mcap_destination_without_touching_raw_evidence() {
        let scratch = ScratchDirectory::new();
        let destination = scratch.path().join("trial.mcap");
        let (raw_path, receipt) = write_complete_raw_fixture(&destination);
        let raw_before = std::fs::read(&raw_path).unwrap();

        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let bus = Arc::new(OutputBus::default());
        {
            let mut stats = stats.lock().unwrap();
            stats.recording.path = Some(raw_path.to_string_lossy().into_owned());
            stats.recording.raw = RawRecordingStats {
                path: Some(raw_path.to_string_lossy().into_owned()),
                bytes_written: receipt.file_bytes_written,
                blocks_written: receipt.blocks_written,
                blocks_admitted: 1,
                finalized: true,
                outcome: wire::RecordingOutcome::Completed,
                error: None,
            };
            stats
                .recording
                .derived
                .live_unavailable("live MCAP admission overflow".into());
        }

        complete_derived_recovery(&stats, &bus);

        let recording = stats.lock().unwrap().recording.clone();
        assert_eq!(recording.derived.phase, DerivedMcapPhase::Unavailable);
        assert!(
            recording
                .derived
                .error
                .as_deref()
                .is_some_and(|error| error.contains(".mcap destination"))
        );
        assert_eq!(std::fs::read(&raw_path).unwrap(), raw_before);
        assert!(!raw_path.with_extension("mcap").exists());
    }

    #[test]
    fn active_raw_evidence_keeps_recording_when_the_derived_mcap_fails() {
        let finish = recording_finish(
            RawTrialState::Active,
            wire::RecordingOutcome::Unknown,
            None,
            Some("MCAP admission overflow"),
            None,
        );
        assert_eq!(
            finish,
            RecordingFinish::Continuing {
                derived_error: Some("MCAP admission overflow".into()),
            }
        );
        assert!(finish.derived_failure());
        assert!(finish.failure_report().is_none());
        let mut recording = recording_with_lifecycle(RecordingLifecycle::Recording);
        finish.apply(&mut recording);
        assert_eq!(recording.phase(), wire::RecordingPhase::Recording);
        assert_eq!(recording.outcome(), wire::RecordingOutcome::Unknown);
        assert!(!recording.finalized());
        assert_eq!(recording.derived.phase, DerivedMcapPhase::LiveUnavailable);
    }

    #[test]
    fn recording_phase_is_projected_from_the_raw_and_derived_artifacts() {
        let mut recording = RecordingStats::default();
        assert_eq!(recording.lifecycle, RecordingLifecycle::Idle);
        recording.path = Some("trial.mcap".into());
        recording.derived.phase = DerivedMcapPhase::Starting;
        recording.project_lifecycle();
        assert_eq!(recording.phase(), wire::RecordingPhase::Starting);
        assert_eq!(recording.outcome(), wire::RecordingOutcome::Unknown);
        assert!(!recording.finalized());

        recording.raw.path = Some("trial.evt3".into());
        recording.derived.phase = DerivedMcapPhase::Live;
        recording.project_lifecycle();
        assert_eq!(recording.phase(), wire::RecordingPhase::Recording);
        assert_eq!(recording.outcome(), wire::RecordingOutcome::Unknown);
        assert!(!recording.finalized());

        recording.raw.finalized = true;
        recording.raw.outcome = wire::RecordingOutcome::Completed;
        recording.derived.phase = DerivedMcapPhase::LiveUnavailable;
        recording.project_lifecycle();
        assert_eq!(recording.phase(), wire::RecordingPhase::Flushing);
        assert_eq!(recording.outcome(), wire::RecordingOutcome::Completed);
        assert!(!recording.finalized());

        recording.derived.phase = DerivedMcapPhase::Complete;
        recording.project_lifecycle();
        assert_eq!(recording.phase(), wire::RecordingPhase::Completed);
        assert!(recording.finalized());

        recording.derived.phase = DerivedMcapPhase::Unavailable;
        recording.project_lifecycle();
        assert_eq!(recording.phase(), wire::RecordingPhase::Completed);
        assert!(recording.finalized());

        recording.raw.outcome = wire::RecordingOutcome::FailedIncomplete;
        recording.raw.finalized = false;
        recording.project_lifecycle();
        assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
        assert_eq!(
            recording.outcome(),
            wire::RecordingOutcome::FailedIncomplete
        );
        assert!(!recording.finalized());

        let mut rejected = RecordingStats::default();
        rejected.derived.phase = DerivedMcapPhase::Failed {
            outcome: wire::RecordingOutcome::AbortedIncomplete,
        };
        rejected.project_lifecycle();
        assert_eq!(rejected.phase(), wire::RecordingPhase::Failed);
        assert_eq!(
            rejected.outcome(),
            wire::RecordingOutcome::AbortedIncomplete
        );
        assert!(!rejected.finalized());
    }

    #[test]
    fn transport_summary_reports_the_explicit_budget_and_every_counter() {
        let telemetry = NativeTransportTelemetry {
            raw_bytes_received: 11,
            raw_bytes_admitted: 12,
            raw_bytes_written: 13,
            raw_blocks_received: 14,
            raw_blocks_admitted: 15,
            raw_blocks_written: 16,
            transport_overflow_count: 17,
            backlog_high_water_blocks: 18,
            oldest_queued_block_age_high_water_us: 19,
            decoded_batch_wait_total_us: 24,
            decoded_batch_wait_high_water_us: 25,
            decoded_batches_dropped: 26,
            decoded_events_dropped: 27,
            decoded_batch_high_water_batches: 28,
        };
        let summary = transport_summary_text(&telemetry, NATIVE_TRANSPORT_BUDGET);
        assert!(summary.len() < 1024);
        for expected in [
            "raw_bytes_received=11",
            "raw_bytes_admitted=12",
            "raw_bytes_written=13",
            "raw_blocks_received=14",
            "raw_blocks_admitted=15",
            "raw_blocks_written=16",
            "transport_overflow_count=17",
            "backlog_high_water_blocks=18",
            "oldest_queued_block_age_high_water_us=19",
            "decoded_batch_wait_total_us=24",
            "decoded_batch_wait_high_water_us=25",
            "decoded_batches_dropped=26",
            "decoded_events_dropped=27",
            "decoded_batch_high_water_batches=28",
            "transport_budget_bytes=134217728",
            "ring_slots=4096",
            "transfer_queue_depth=32",
        ] {
            assert!(summary.contains(expected), "missing {expected}");
        }
    }
}
