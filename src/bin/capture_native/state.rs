use std::sync::{Arc, Mutex};

use capture_protocol_core::wire;
use native_recording::{
    NativeRecordingPhase, NativeRecordingStats,
};
use native_stream_types::NativeBatch;
use prophesee_events::raw_evt3::RawDerivationReport;

use crate::diagnostic_category::DiagnosticCategory;

use super::{
    output::{OutputBus, OutputFailure},
    rate_window::EventRateWindow,
    recording_error::{
        DerivedOutputFailure, RawFinalizeFailure, RawFinalizeFailureKind, RecordingFailureScope,
        RecordingLifecycleError, RecordingStartFailure,
    },
};

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum RawTrialState {
    #[default]
    Absent,
    Active {
        path: String,
    },
    Complete {
        path: String,
        bytes_written: u64,
        blocks_admitted: u64,
        blocks_written: u64,
    },
    Incomplete {
        path: String,
        bytes_written: u64,
        blocks_admitted: u64,
        blocks_written: u64,
        outcome: wire::RecordingOutcome,
        failure: RawFinalizeFailure,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RawTrialPhase {
    Absent,
    Active,
    Complete,
    Incomplete,
}

impl RawTrialState {
    pub(super) fn active(path: String) -> Self {
        Self::Active { path }
    }

    pub(super) fn phase(&self) -> RawTrialPhase {
        match self {
            Self::Absent => RawTrialPhase::Absent,
            Self::Active { .. } => RawTrialPhase::Active,
            Self::Complete { .. } => RawTrialPhase::Complete,
            Self::Incomplete { .. } => RawTrialPhase::Incomplete,
        }
    }

    pub(super) fn path(&self) -> Option<&str> {
        match self {
            Self::Absent => None,
            Self::Active { path } | Self::Complete { path, .. } | Self::Incomplete { path, .. } => {
                Some(path)
            }
        }
    }

    pub(super) fn bytes_written(&self) -> u64 {
        match self {
            Self::Absent | Self::Active { .. } => 0,
            Self::Complete { bytes_written, .. } | Self::Incomplete { bytes_written, .. } => {
                *bytes_written
            }
        }
    }

    pub(super) fn blocks_admitted(&self) -> u64 {
        match self {
            Self::Absent | Self::Active { .. } => 0,
            Self::Complete {
                blocks_admitted, ..
            }
            | Self::Incomplete {
                blocks_admitted, ..
            } => *blocks_admitted,
        }
    }

    pub(super) fn blocks_written(&self) -> u64 {
        match self {
            Self::Absent | Self::Active { .. } => 0,
            Self::Complete { blocks_written, .. } | Self::Incomplete { blocks_written, .. } => {
                *blocks_written
            }
        }
    }

    pub(super) fn outcome(&self) -> wire::RecordingOutcome {
        match self {
            Self::Absent | Self::Active { .. } => wire::RecordingOutcome::Unknown,
            Self::Complete { .. } => wire::RecordingOutcome::Completed,
            Self::Incomplete { outcome, .. } => *outcome,
        }
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.failure().map(RawFinalizeFailure::message)
    }

    pub(super) fn failure(&self) -> Option<&RawFinalizeFailure> {
        match self {
            Self::Incomplete { failure, .. } => Some(failure),
            Self::Absent | Self::Active { .. } | Self::Complete { .. } => None,
        }
    }

    pub(super) fn finalized(&self) -> bool {
        matches!(self, Self::Complete { .. })
    }

    pub(super) fn wire_phase(&self) -> wire::RawEvidencePhase {
        match self.phase() {
            RawTrialPhase::Absent => wire::RawEvidencePhase::Idle,
            RawTrialPhase::Active => wire::RawEvidencePhase::Recording,
            RawTrialPhase::Complete => wire::RawEvidencePhase::Complete,
            RawTrialPhase::Incomplete => wire::RawEvidencePhase::Failed,
        }
    }

    pub(super) fn summary_label(&self) -> &'static str {
        match self.phase() {
            RawTrialPhase::Absent => "absent",
            RawTrialPhase::Active => "active",
            RawTrialPhase::Complete => "complete",
            RawTrialPhase::Incomplete => "incomplete",
        }
    }

    pub(super) fn fail_finalization(&mut self, failure: RawFinalizeFailure) -> bool {
        let (path, bytes_written, blocks_admitted, blocks_written) = match self {
            Self::Absent => return false,
            Self::Active { path } => (path.clone(), 0, 0, 0),
            Self::Complete {
                path,
                bytes_written,
                blocks_admitted,
                blocks_written,
            }
            | Self::Incomplete {
                path,
                bytes_written,
                blocks_admitted,
                blocks_written,
                ..
            } => (
                path.clone(),
                *bytes_written,
                *blocks_admitted,
                *blocks_written,
            ),
        };
        let outcome = failure.outcome();
        *self = Self::Incomplete {
            path,
            bytes_written,
            blocks_admitted,
            blocks_written,
            outcome,
            failure,
        };
        true
    }

    pub(super) fn set_incomplete_outcome(&mut self, outcome: wire::RecordingOutcome) {
        if let Self::Incomplete {
            outcome: current, ..
        } = self
        {
            *current = outcome;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DerivedMcapPhase {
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
    pub(super) fn wire_phase(self) -> wire::DerivedMcapPhase {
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

    pub(super) fn summary_label(self) -> &'static str {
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
pub(super) struct DerivedMcapStats {
    pub(super) phase: DerivedMcapPhase,
    pub(super) path: Option<String>,
    pub(super) events_written: u64,
    pub(super) triggers_written: u64,
    pub(super) bytes_written: u64,
    pub(super) queue_bytes: usize,
    pub(super) high_water_bytes: usize,
    pub(super) live_failures: u64,
    pub(super) admission_failures: u64,
    pub(super) recovery_attempts: u32,
    pub(super) derivation_elapsed_ms: u64,
    pub(super) failure: Option<DerivedOutputFailure>,
    pub(super) piezo_samples_written: u64,
}

impl DerivedMcapStats {
    pub(super) fn live_progress(&mut self, snapshot: &NativeRecordingStats) {
        self.events_written = snapshot.events_written;
        self.triggers_written = snapshot.triggers_written;
        self.piezo_samples_written = snapshot.piezo_samples_written;
        self.bytes_written = snapshot.bytes_written;
        self.queue_bytes = snapshot.queue_bytes;
        self.high_water_bytes = self.high_water_bytes.max(snapshot.queue_high_water_bytes);
        if snapshot.phase == NativeRecordingPhase::Failed {
            self.live_unavailable(DerivedOutputFailure::from_native_snapshot(snapshot));
        }
    }

    pub(super) fn live_unavailable(&mut self, failure: DerivedOutputFailure) {
        if !matches!(
            self.phase,
            DerivedMcapPhase::LiveUnavailable
                | DerivedMcapPhase::DerivingFromRaw
                | DerivedMcapPhase::Complete
                | DerivedMcapPhase::Unavailable
        ) {
            self.live_failures = self.live_failures.saturating_add(1);
            if failure.is_admission() {
                self.admission_failures = self.admission_failures.saturating_add(1);
            }
        }
        self.phase = DerivedMcapPhase::LiveUnavailable;
        self.failure = Some(failure);
        self.queue_bytes = 0;
    }

    pub(super) fn begin_derivation(&mut self) {
        self.phase = DerivedMcapPhase::DerivingFromRaw;
        self.recovery_attempts = self.recovery_attempts.saturating_add(1);
        self.failure = None;
        self.queue_bytes = 0;
    }

    pub(super) fn derivation_complete(&mut self, report: &RawDerivationReport) {
        self.phase = DerivedMcapPhase::Complete;
        self.events_written = report.event_count;
        self.triggers_written = report.trigger_count;
        self.bytes_written = report.output_bytes;
        self.piezo_samples_written = report.piezo_sample_count;
        self.queue_bytes = 0;
        self.failure = None;
    }

    pub(super) fn derivation_failed(&mut self, failure: DerivedOutputFailure) {
        self.phase = DerivedMcapPhase::Unavailable;
        self.failure = Some(failure);
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.failure.as_ref().map(DerivedOutputFailure::message)
    }

    pub(super) fn is_complete(&self) -> bool {
        self.phase == DerivedMcapPhase::Complete
    }

    pub(super) fn is_unavailable(&self) -> bool {
        matches!(
            self.phase,
            DerivedMcapPhase::LiveUnavailable | DerivedMcapPhase::Unavailable
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RecordingLifecycle {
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
    fn project(raw: &RawTrialState, derived: &DerivedMcapStats) -> Self {
        match raw.phase() {
            RawTrialPhase::Absent => match derived.phase {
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
            RawTrialPhase::Active => Self::Recording,
            RawTrialPhase::Incomplete => Self::Failed {
                outcome: raw.outcome(),
            },
            RawTrialPhase::Complete => match derived.phase {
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

    pub(super) fn phase(self) -> wire::RecordingPhase {
        match self {
            Self::Idle => wire::RecordingPhase::Idle,
            Self::Starting => wire::RecordingPhase::Starting,
            Self::Recording => wire::RecordingPhase::Recording,
            Self::Flushing => wire::RecordingPhase::Flushing,
            Self::Completed => wire::RecordingPhase::Completed,
            Self::Failed { .. } => wire::RecordingPhase::Failed,
        }
    }

    pub(super) fn outcome(self) -> wire::RecordingOutcome {
        match self {
            Self::Flushing | Self::Completed => wire::RecordingOutcome::Completed,
            Self::Failed { outcome } => outcome,
            Self::Idle | Self::Starting | Self::Recording => wire::RecordingOutcome::Unknown,
        }
    }

    pub(super) fn finalized(self) -> bool {
        self == Self::Completed
    }
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct RecordingStats {
    pub(super) path: Option<String>,
    pub(super) failure: Option<RecordingLifecycleError>,
    pub(super) raw: RawTrialState,
    pub(super) derived: DerivedMcapStats,
}

impl RecordingStats {
    pub(super) fn lifecycle(&self) -> RecordingLifecycle {
        RecordingLifecycle::project(&self.raw, &self.derived)
    }

    pub(super) fn phase(&self) -> wire::RecordingPhase {
        self.lifecycle().phase()
    }

    pub(super) fn outcome(&self) -> wire::RecordingOutcome {
        self.lifecycle().outcome()
    }

    pub(super) fn finalized(&self) -> bool {
        self.lifecycle().finalized()
    }

    pub(super) fn error_text(&self) -> Option<String> {
        recording_error_text(self)
    }

    pub(super) fn primary_failure_category(&self) -> Option<DiagnosticCategory> {
        recording_primary_category(self)
    }

    pub(super) fn failure_scope(&self) -> Option<RecordingFailureScope> {
        self.raw
            .failure()
            .map(RawFinalizeFailure::scope)
            .or_else(|| self.failure.as_ref().map(RecordingLifecycleError::scope))
    }

    pub(super) fn note_derived_failure(&mut self, failure: DerivedOutputFailure) {
        self.derived.live_unavailable(failure.clone());
        self.failure = Some(RecordingLifecycleError::DerivedOutput(failure));
    }

    pub(super) fn record_start_rejection(&mut self, failure: RecordingStartFailure) {
        self.failure = Some(RecordingLifecycleError::StartRejected(failure));
    }

    pub(super) fn clear_failure(&mut self) {
        self.failure = None;
    }
}

#[derive(Default)]
pub(super) struct AcquisitionStats {
    pub(super) sensor_clock_us: u64,
    pub(super) first_sensor_clock_us: Option<u64>,
    pub(super) total_events: u64,
    pub(super) positive_events: u64,
    pub(super) negative_events: u64,
    pub(super) session_events: u64,
    pub(super) session_positive_events: u64,
    pub(super) session_negative_events: u64,
    pub(super) rate_window: EventRateWindow,
    pub(super) total_rate_hz: f64,
    pub(super) positive_rate_hz: f64,
    pub(super) negative_rate_hz: f64,
    pub(super) backlog: u32,
    pub(super) dropped_packets: u64,
    pub(super) dropped_packets_available: bool,
    pub(super) driver_status_available: bool,
    pub(super) delivery_latency_ms: f64,
}

#[derive(Default)]
pub(super) struct PreviewStats {
    pub(super) sequence: u64,
    pub(super) accumulation_ms: u32,
    pub(super) fps: f64,
    pub(super) paused: bool,
    pub(super) skipped_batches: u64,
    pub(super) processing_ms: f64,
    pub(super) applied_generation: u64,
    pub(super) applied_settings:
        Option<capture_protocol_core::configuration::VisualizationSettings>,
    pub(super) display_policy: Option<super::native_display_policy::AppliedDisplay>,
    pub(super) error: Option<String>,
}

#[derive(Default)]
pub(super) struct StreamStats {
    pub(super) acquisition: AcquisitionStats,
    pub(super) preview: PreviewStats,
    pub(super) recording: RecordingStats,
    pub(super) visualization: VisualizationStats,
    pub(super) piezo: PiezoStats,
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct PiezoStats {
    pub(super) phase: wire::PiezoPhase,
    pub(super) port: Option<String>,
    pub(super) message: Option<String>,
    pub(super) samples_received: u64,
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct VisualizationStats {
    pub(super) generation: u64,
    pub(super) phase: wire::VisualizationPhase,
    pub(super) sampled_events: u64,
    pub(super) skipped_batches: u64,
    pub(super) queue_bytes: usize,
    pub(super) error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RecordingFinish {
    Continuing {
        derived_failure: Option<DerivedOutputFailure>,
    },
    Finalized {
        derived_failure: Option<DerivedOutputFailure>,
    },
    Rejected {
        outcome: wire::RecordingOutcome,
        failure: DerivedOutputFailure,
    },
    Incomplete {
        outcome: wire::RecordingOutcome,
        failure: RawFinalizeFailure,
        derived_failure: Option<DerivedOutputFailure>,
    },
}

impl RecordingFinish {
    pub(super) fn derived_failure(&self) -> bool {
        match self {
            Self::Continuing { derived_failure } | Self::Finalized { derived_failure } => {
                derived_failure.is_some()
            }
            Self::Rejected { .. } | Self::Incomplete { .. } => false,
        }
    }

    pub(super) fn failure_report(&self) -> Option<String> {
        match self {
            Self::Rejected { failure, .. } => Some(failure.message().to_owned()),
            Self::Incomplete {
                failure,
                derived_failure,
                ..
            } => Some(match derived_failure {
                Some(derived) if derived.message() != failure.message() => format!(
                    "{}; derived event MCAP: {}",
                    failure.message(),
                    derived.message()
                ),
                _ => failure.message().to_owned(),
            }),
            Self::Continuing { .. } | Self::Finalized { .. } => None,
        }
    }

    pub(super) fn failure_category(&self) -> Option<DiagnosticCategory> {
        match self {
            Self::Rejected { failure, .. } => Some(failure.category()),
            Self::Incomplete { failure, .. } => Some(failure.category()),
            Self::Continuing { .. } | Self::Finalized { .. } => None,
        }
    }

    pub(super) fn apply(&self, recording: &mut RecordingStats) {
        match self {
            Self::Continuing { derived_failure } | Self::Finalized { derived_failure } => {
                match derived_failure {
                    Some(failure) => recording.note_derived_failure(failure.clone()),
                    None => {
                        if matches!(self, Self::Finalized { .. }) {
                            recording.derived.phase = DerivedMcapPhase::Complete;
                            recording.derived.failure = None;
                            recording.failure = None;
                        }
                    }
                }
            }
            Self::Rejected { outcome, failure } => {
                recording.derived.phase = DerivedMcapPhase::Failed { outcome: *outcome };
                recording.derived.failure = Some(failure.clone());
                recording.failure = Some(RecordingLifecycleError::DerivedOutput(failure.clone()));
            }
            Self::Incomplete {
                outcome,
                failure,
                derived_failure,
            } => {
                if recording.raw.failure().is_none() {
                    recording.raw.fail_finalization(failure.clone());
                }
                recording.raw.set_incomplete_outcome(*outcome);
                match derived_failure {
                    Some(derived) => recording.note_derived_failure(derived.clone()),
                    None => recording.failure = None,
                }
            }
        }
    }
}

fn combine_derived_failures(
    prior_failure: Option<&DerivedOutputFailure>,
    finalize_failure: Option<&DerivedOutputFailure>,
) -> Option<DerivedOutputFailure> {
    match (prior_failure, finalize_failure) {
        (Some(prior), Some(finalize)) if prior.message() == finalize.message() => {
            Some(prior.clone())
        }
        (Some(prior), Some(finalize)) => Some(
            prior.with_message(format!("{}; {}", prior.message(), finalize.message())),
        ),
        (Some(prior), None) => Some(prior.clone()),
        (None, Some(finalize)) => Some(finalize.clone()),
        (None, None) => None,
    }
}

pub(super) fn recording_finish(
    raw: RawTrialPhase,
    raw_outcome: wire::RecordingOutcome,
    raw_failure: Option<&RawFinalizeFailure>,
    prior_failure: Option<&DerivedOutputFailure>,
    finalize_failure: Option<&DerivedOutputFailure>,
) -> RecordingFinish {
    let derived_failure = combine_derived_failures(prior_failure, finalize_failure);
    match raw {
        RawTrialPhase::Absent => match derived_failure {
            Some(failure) => RecordingFinish::Rejected {
                outcome: wire::RecordingOutcome::FailedIncomplete,
                failure,
            },
            None => RecordingFinish::Finalized {
                derived_failure: None,
            },
        },
        RawTrialPhase::Active => RecordingFinish::Continuing { derived_failure },
        RawTrialPhase::Complete => RecordingFinish::Finalized { derived_failure },
        RawTrialPhase::Incomplete => {
            let failure = raw_failure.cloned().unwrap_or_else(|| {
                RawFinalizeFailure::new(
                    RawFinalizeFailureKind::IncompleteEvidence,
                    wire::RecordingOutcome::FailedIncomplete,
                    "raw EVT3 evidence is incomplete",
                )
            });
            let derived_failure =
                derived_failure.filter(|derived| derived.message() != failure.message());
            let outcome = match raw_outcome {
                wire::RecordingOutcome::AbortedIncomplete => {
                    wire::RecordingOutcome::AbortedIncomplete
                }
                _ => wire::RecordingOutcome::FailedIncomplete,
            };
            RecordingFinish::Incomplete {
                outcome,
                failure,
                derived_failure,
            }
        }
    }
}

#[derive(PartialEq, Eq)]
struct RecordingDiagnosticsKey {
    lifecycle: RecordingLifecycle,
    path: Option<String>,
    failure: Option<RecordingLifecycleError>,
    raw_phase: RawTrialPhase,
    raw_path: Option<String>,
    raw_outcome: wire::RecordingOutcome,
    raw_failure: Option<RawFinalizeFailure>,
    derived_phase: DerivedMcapPhase,
    derived_failure: Option<DerivedOutputFailure>,
    derived_path: Option<String>,
}

impl RecordingDiagnosticsKey {
    fn capture(recording: &RecordingStats) -> Self {
        Self {
            lifecycle: recording.lifecycle(),
            path: recording.path.clone(),
            failure: recording.failure.clone(),
            raw_phase: recording.raw.phase(),
            raw_path: recording.raw.path().map(str::to_owned),
            raw_outcome: recording.raw.outcome(),
            raw_failure: recording.raw.failure().cloned(),
            derived_phase: recording.derived.phase,
            derived_failure: recording.derived.failure.clone(),
            derived_path: recording.derived.path.clone(),
        }
    }
}

pub(super) fn update_recording_stats(
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
    update: impl FnOnce(&mut RecordingStats),
) {
    let critical = {
        let mut stats = stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let prior = RecordingDiagnosticsKey::capture(&stats.recording);
        update(&mut stats.recording);
        prior != RecordingDiagnosticsKey::capture(&stats.recording)
    };
    if critical {
        bus.force_diagnostics();
    } else {
        bus.request_diagnostics();
    }
}

pub(super) fn publish_recording_failure(
    bus: &OutputBus,
    category: DiagnosticCategory,
    message: &str,
) {
    if let Err(reason) = bus.publish_recording_failure(category.clone(), message) {
        bus.fail_output(OutputFailure::Report {
            category,
            message: message.chars().take(512).collect(),
            reason,
        });
    }
}

pub(super) fn copy_recording_progress(
    recording: &mut RecordingStats,
    snapshot: &NativeRecordingStats,
) {
    recording.derived.live_progress(snapshot);
}

pub(super) fn record_batch_stats(stats: &mut StreamStats, batch: &NativeBatch) {
    let event_count = batch.events.len() as u64;
    let mut positive = 0u64;
    let mut newest_event_us = None;
    for event in &batch.events {
        if event.on {
            positive = positive.saturating_add(1);
        }
        newest_event_us =
            Some(newest_event_us.map_or(event.t_us, |current: u64| current.max(event.t_us)));
        stats
            .acquisition
            .rate_window
            .observe_event(event.t_us, event.on);
    }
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
    let latest_sensor_clock_us = newest_event_us.map_or(batch.sensor_clock_us, |newest| {
        batch.sensor_clock_us.max(newest)
    });
    stats
        .acquisition
        .rate_window
        .advance_to(latest_sensor_clock_us);
    let rates = stats.acquisition.rate_window.rates();
    stats.acquisition.total_rate_hz = rates.total_hz;
    stats.acquisition.positive_rate_hz = rates.positive_hz;
    stats.acquisition.negative_rate_hz = rates.negative_hz;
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

pub(super) fn reset_acquisition_stats_for_reopen(stats: &Arc<Mutex<StreamStats>>) {
    let mut stats = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    stats.acquisition.sensor_clock_us = 0;
    stats.acquisition.first_sensor_clock_us = None;
    stats.acquisition.session_events = 0;
    stats.acquisition.session_positive_events = 0;
    stats.acquisition.session_negative_events = 0;
    stats.acquisition.rate_window.reset();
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

pub(super) fn update_visualization_snapshot(
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
    snapshot: &super::native_rerun::Snapshot,
) {
    let phase = match snapshot.phase {
        super::native_rerun::Phase::Connecting => wire::VisualizationPhase::Connecting,
        super::native_rerun::Phase::Disabled => wire::VisualizationPhase::Disabled,
        super::native_rerun::Phase::Failed => wire::VisualizationPhase::Failed,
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

pub(super) fn reset_visualization_snapshot(stats: &Arc<Mutex<StreamStats>>, bus: &OutputBus) {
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

pub(super) fn recording_raw_phase(stats: &Arc<Mutex<StreamStats>>) -> RawTrialPhase {
    stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .recording
        .raw
        .phase()
}

pub(super) fn raw_trial_snapshot(
    stats: &Arc<Mutex<StreamStats>>,
) -> (
    RawTrialPhase,
    wire::RecordingOutcome,
    Option<RawFinalizeFailure>,
) {
    let stats = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (
        stats.recording.raw.phase(),
        stats.recording.raw.outcome(),
        stats.recording.raw.failure().cloned(),
    )
}

pub(super) fn recording_error_text(recording: &RecordingStats) -> Option<String> {
    let raw_error = recording.raw.failure().map(RawFinalizeFailure::message);
    let derived_failure = match &recording.failure {
        Some(RecordingLifecycleError::DerivedOutput(failure)) => Some(failure),
        Some(_) => None,
        None => recording.derived.failure.as_ref(),
    };
    let other_error = match &recording.failure {
        Some(RecordingLifecycleError::DerivedOutput(_)) | None => None,
        Some(failure) => Some(failure.message()),
    };
    match (raw_error, derived_failure) {
        (Some(raw), Some(derived)) => {
            Some(format!("{raw}; derived event MCAP: {}", derived.message()))
        }
        (Some(raw), None) => Some(raw.to_owned()),
        (None, Some(derived)) if recording.raw.path().is_some() => {
            Some(format!("derived event MCAP: {}", derived.message()))
        }
        (None, Some(derived)) => Some(derived.message().to_owned()),
        (None, None) => other_error.map(str::to_owned),
    }
}

pub(super) fn recording_primary_category(
    recording: &RecordingStats,
) -> Option<DiagnosticCategory> {
    if let Some(raw) = recording.raw.failure() {
        return Some(raw.category());
    }
    if let Some(failure) = &recording.failure {
        return Some(failure.category());
    }
    recording
        .derived
        .failure
        .as_ref()
        .map(DerivedOutputFailure::category)
}

pub(super) fn recording_report(
    stats: &StreamStats,
    recording_queue_bytes: usize,
) -> capture_protocol_core::RecordingReport {
    let recording = &stats.recording;
    let raw = &recording.raw;
    let derived = &recording.derived;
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
        error_category: recording_primary_category(recording)
            .map(|category| category.as_str().to_owned()),
        outcome: recording.outcome(),
        raw_evidence: capture_protocol_core::RawEvidenceReport {
            phase: raw.wire_phase(),
            path: raw.path().map(str::to_owned),
            bytes_written: raw.bytes_written(),
            blocks_written: raw.blocks_written(),
            blocks_admitted: raw.blocks_admitted(),
            finalized: raw.finalized(),
            error: raw.error().map(str::to_owned),
            error_category: raw
                .failure()
                .map(|failure| failure.category().as_str().to_owned()),
        },
        derived_mcap: capture_protocol_core::DerivedMcapReport {
            phase: derived.phase.wire_phase(),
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
            error: derived.error().map(str::to_owned),
            error_category: derived
                .failure
                .as_ref()
                .map(|failure| failure.category().as_str().to_owned()),
            piezo_samples_written: derived.piezo_samples_written,
        },
    }
}

pub(super) fn recording_summary_text(recording: &RecordingStats) -> String {
    format!(
        "phase={:?} outcome={:?} finalized={} path={:?} raw_state={} raw_path={:?} raw_bytes={} raw_blocks_written={} raw_blocks_admitted={} raw_finalized={} raw_error={:?} mcap_state={} mcap_path={:?} mcap_events={} mcap_triggers={} mcap_bytes={} mcap_queue_bytes={} mcap_queue_high_water_bytes={} mcap_live_failures={} mcap_admission_failures={} mcap_recovery_attempts={} mcap_derivation_ms={} mcap_error={:?}",
        recording.phase(),
        recording.outcome(),
        recording.finalized(),
        recording.path,
        recording.raw.summary_label(),
        recording.raw.path(),
        recording.raw.bytes_written(),
        recording.raw.blocks_written(),
        recording.raw.blocks_admitted(),
        recording.raw.finalized(),
        recording.raw.error(),
        recording.derived.phase.summary_label(),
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
        recording.derived.error(),
    )
}
