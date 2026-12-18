use std::time::{Duration, Instant};

use gpui::SharedString;

use crate::capture_protocol::{
    AcquisitionDiagnostics, DerivedMcapDiagnostics, DisplayAdjustmentDiagnostics,
    RawEvidenceDiagnostics, RecordingDiagnostics, Source, VisualizationDiagnostics, wire,
};
use crate::process_supervisor::{Phase, Snapshot};
use crate::session_diagnostics::plain_diagnostic_text;
use crate::ui_design::{self, CountUnit, DurationInput};

pub(crate) const TELEMETRY_SAMPLE_INTERVAL: Duration = Duration::from_millis(250);
pub(crate) const PRIMARY_GROUP_WIDTH_REM: f32 = 18.5;
pub(crate) const PRIMARY_VALUE_COLUMN_WIDTH_REM: f32 = 8.25;
pub(crate) const MEASUREMENTS_TITLE: &str = "Measurements";
const EVENTS_TITLE: &str = "Events";
const PREVIEW_TITLE: &str = "Preview";
const RECORDING_TITLE: &str = "Recording";
const SESSION_TITLE: &str = "Session";
const EVENT_STREAM_TITLE: &str = "Event stream";
const RECORDING_OUTPUT_TITLE: &str = "Recording output";
const PREVIEW_PIPELINE_TITLE: &str = "Preview pipeline";
const DISPLAY_ADJUSTMENT_TITLE: &str = "Display adjustment";
const VIEWER_TITLE: &str = "Rerun viewer";

#[derive(Default)]
pub(crate) struct SnapshotUpdateGate {
    pub(crate) last_published_at: Option<Instant>,
}

impl SnapshotUpdateGate {
    pub(crate) fn should_publish(&mut self, now: Instant) -> bool {
        if self
            .last_published_at
            .is_some_and(|last| now.saturating_duration_since(last) < TELEMETRY_SAMPLE_INTERVAL)
        {
            return false;
        }
        self.last_published_at = Some(now);
        true
    }
}

#[derive(Default)]
pub(crate) struct RenderedCadenceSampler {
    source: Option<Source>,
    last_sequence: Option<u64>,
    sample_started_at: Option<Instant>,
    intervals: u64,
}

impl RenderedCadenceSampler {
    pub(crate) fn reset(&mut self, source: Option<Source>) {
        *self = Self {
            source,
            ..Self::default()
        };
    }

    pub(crate) fn observe(&mut self, source: Source, sequence: u64, now: Instant) -> Option<f64> {
        if self.source != Some(source) {
            self.reset(Some(source));
        }
        if self
            .last_sequence
            .is_some_and(|previous| sequence <= previous)
        {
            return None;
        }
        self.last_sequence = Some(sequence);
        let Some(started_at) = self.sample_started_at else {
            self.sample_started_at = Some(now);
            self.intervals = 0;
            return None;
        };
        self.intervals = self.intervals.saturating_add(1);
        let elapsed = now.saturating_duration_since(started_at);
        if elapsed < TELEMETRY_SAMPLE_INTERVAL {
            return None;
        }
        let rate = self.intervals as f64 / elapsed.as_secs_f64();
        self.sample_started_at = Some(now);
        self.intervals = 0;
        rate.is_finite().then_some(rate)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LoopPass {
    pub(crate) events: u64,
    pub(crate) seconds: f64,
}

#[derive(Default)]
pub(crate) struct LoopPassTracker {
    last_cursor_us: Option<u64>,
    pass_start_total: Option<u64>,
    pass_started_at: Option<Instant>,
    pub(crate) last_pass: Option<LoopPass>,
}

impl LoopPassTracker {
    pub(crate) fn observe(
        &mut self,
        looping: bool,
        cursor_us: u64,
        total_events: Option<u64>,
        now: Instant,
    ) {
        if !looping {
            *self = Self::default();
            return;
        }
        let Some(total_events) = total_events else {
            return;
        };
        if let Some(previous) = self.last_cursor_us
            && cursor_us < previous
        {
            if let (Some(start_total), Some(started_at)) =
                (self.pass_start_total, self.pass_started_at)
            {
                let seconds = now.saturating_duration_since(started_at).as_secs_f64();
                if seconds > 0.0 {
                    self.last_pass = Some(LoopPass {
                        events: total_events.saturating_sub(start_total),
                        seconds,
                    });
                }
            }
            self.pass_start_total = Some(total_events);
            self.pass_started_at = Some(now);
        } else if self.pass_start_total.is_none() {
            self.pass_start_total = Some(total_events);
            self.pass_started_at = Some(now);
        }
        self.last_cursor_us = Some(cursor_us);
    }

    pub(crate) fn summary(&self) -> Option<String> {
        let pass = self.last_pass?;
        Some(format!(
            "loop pass {} · {}",
            ui_design::format_count(Some(pass.events), CountUnit::Events),
            ui_design::format_rate_hz(Some(pass.events as f64 / pass.seconds))
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RecordingPublicationKey<'a> {
    phase: Option<wire::RecordingPhase>,
    finalized: bool,
    error: Option<&'a str>,
    raw_phase: Option<wire::RawEvidencePhase>,
    raw_error: Option<&'a str>,
    raw_bytes_written: Option<u64>,
    derived_phase: Option<wire::DerivedMcapPhase>,
    derived_error: Option<&'a str>,
    derived_queue_high_water_bytes: Option<u64>,
    derived_live_failures: Option<u64>,
    derived_admission_failures: Option<u64>,
    derived_derivation_elapsed_ms: Option<u64>,
    derived_recovery_attempts: u32,
}

impl<'a> RecordingPublicationKey<'a> {
    fn from_diagnostics(diagnostics: &'a RecordingDiagnostics) -> Self {
        Self {
            phase: diagnostics.phase,
            finalized: diagnostics.finalized,
            error: diagnostics.error.as_deref(),
            raw_phase: diagnostics.raw_evidence.phase,
            raw_error: diagnostics.raw_evidence.error.as_deref(),
            raw_bytes_written: diagnostics.raw_evidence.bytes_written,
            derived_phase: diagnostics.derived_mcap.phase,
            derived_error: diagnostics.derived_mcap.error.as_deref(),
            derived_queue_high_water_bytes: diagnostics.derived_mcap.queue_high_water_bytes,
            derived_live_failures: diagnostics.derived_mcap.live_failures,
            derived_admission_failures: diagnostics.derived_mcap.admission_failures,
            derived_derivation_elapsed_ms: diagnostics.derived_mcap.derivation_elapsed_ms,
            derived_recovery_attempts: diagnostics.derived_mcap.recovery_attempts,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VisualizationPublicationKey<'a> {
    phase: Option<wire::VisualizationPhase>,
    error: Option<&'a str>,
}

impl<'a> VisualizationPublicationKey<'a> {
    fn from_diagnostics(diagnostics: &'a VisualizationDiagnostics) -> Self {
        Self {
            phase: diagnostics.phase,
            error: diagnostics.error.as_deref(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DiagnosticsPublicationKey<'a> {
    recording: RecordingPublicationKey<'a>,
    preview_paused: bool,
    visualization: VisualizationPublicationKey<'a>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OwnedRecordingPublicationKey {
    phase: Option<wire::RecordingPhase>,
    finalized: bool,
    error: Option<String>,
    raw_phase: Option<wire::RawEvidencePhase>,
    raw_error: Option<String>,
    raw_bytes_written: Option<u64>,
    derived_phase: Option<wire::DerivedMcapPhase>,
    derived_error: Option<String>,
    derived_queue_high_water_bytes: Option<u64>,
    derived_live_failures: Option<u64>,
    derived_admission_failures: Option<u64>,
    derived_derivation_elapsed_ms: Option<u64>,
    derived_recovery_attempts: u32,
}

impl OwnedRecordingPublicationKey {
    fn from_diagnostics(diagnostics: &RecordingDiagnostics) -> Self {
        Self {
            phase: diagnostics.phase,
            finalized: diagnostics.finalized,
            error: diagnostics.error.clone(),
            raw_phase: diagnostics.raw_evidence.phase,
            raw_error: diagnostics.raw_evidence.error.clone(),
            raw_bytes_written: diagnostics.raw_evidence.bytes_written,
            derived_phase: diagnostics.derived_mcap.phase,
            derived_error: diagnostics.derived_mcap.error.clone(),
            derived_queue_high_water_bytes: diagnostics.derived_mcap.queue_high_water_bytes,
            derived_live_failures: diagnostics.derived_mcap.live_failures,
            derived_admission_failures: diagnostics.derived_mcap.admission_failures,
            derived_derivation_elapsed_ms: diagnostics.derived_mcap.derivation_elapsed_ms,
            derived_recovery_attempts: diagnostics.derived_mcap.recovery_attempts,
        }
    }

    fn matches(&self, key: &RecordingPublicationKey<'_>) -> bool {
        self.phase == key.phase
            && self.finalized == key.finalized
            && self.error.as_deref() == key.error
            && self.raw_phase == key.raw_phase
            && self.raw_error.as_deref() == key.raw_error
            && self.raw_bytes_written == key.raw_bytes_written
            && self.derived_phase == key.derived_phase
            && self.derived_error.as_deref() == key.derived_error
            && self.derived_queue_high_water_bytes == key.derived_queue_high_water_bytes
            && self.derived_live_failures == key.derived_live_failures
            && self.derived_admission_failures == key.derived_admission_failures
            && self.derived_derivation_elapsed_ms == key.derived_derivation_elapsed_ms
            && self.derived_recovery_attempts == key.derived_recovery_attempts
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OwnedVisualizationPublicationKey {
    phase: Option<wire::VisualizationPhase>,
    error: Option<String>,
}

impl OwnedVisualizationPublicationKey {
    fn from_diagnostics(diagnostics: &VisualizationDiagnostics) -> Self {
        Self {
            phase: diagnostics.phase,
            error: diagnostics.error.clone(),
        }
    }

    fn matches(&self, key: &VisualizationPublicationKey<'_>) -> bool {
        self.phase == key.phase && self.error.as_deref() == key.error
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OwnedDiagnosticsPublicationKey {
    recording: OwnedRecordingPublicationKey,
    preview_paused: bool,
    visualization: OwnedVisualizationPublicationKey,
}

impl OwnedDiagnosticsPublicationKey {
    fn from_diagnostics(diagnostics: &crate::capture_protocol::Diagnostics) -> Self {
        Self {
            recording: OwnedRecordingPublicationKey::from_diagnostics(&diagnostics.recording),
            preview_paused: diagnostics.preview.paused,
            visualization: OwnedVisualizationPublicationKey::from_diagnostics(
                &diagnostics.visualization,
            ),
        }
    }

    fn matches(&self, key: &DiagnosticsPublicationKey<'_>) -> bool {
        self.recording.matches(&key.recording)
            && self.preview_paused == key.preview_paused
            && self.visualization.matches(&key.visualization)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OwnedPublicationKey {
    source: Option<Source>,
    phase: Phase,
    diagnostics: Option<OwnedDiagnosticsPublicationKey>,
}

impl Default for OwnedPublicationKey {
    fn default() -> Self {
        Self {
            source: None,
            phase: Phase::Idle,
            diagnostics: None,
        }
    }
}

impl OwnedPublicationKey {
    pub(crate) fn from_snapshot(snapshot: &Snapshot) -> Self {
        Self {
            source: snapshot.source,
            phase: snapshot.phase.clone(),
            diagnostics: snapshot
                .diagnostics
                .as_ref()
                .map(OwnedDiagnosticsPublicationKey::from_diagnostics),
        }
    }

    pub(crate) fn matches_snapshot(&self, snapshot: &Snapshot) -> bool {
        if self.source != snapshot.source || self.phase != snapshot.phase {
            return false;
        }
        match (&self.diagnostics, snapshot.diagnostics.as_ref()) {
            (None, None) => true,
            (Some(owned), Some(current)) => owned.matches(&DiagnosticsPublicationKey {
                recording: RecordingPublicationKey::from_diagnostics(&current.recording),
                preview_paused: current.preview.paused,
                visualization: VisualizationPublicationKey::from_diagnostics(
                    &current.visualization,
                ),
            }),
            (Some(_), None) | (None, Some(_)) => false,
        }
    }
}

#[cfg(test)]
thread_local! {
    static TELEMETRY_VIEW_DERIVES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn telemetry_view_derive_count_for_test() -> u64 {
    TELEMETRY_VIEW_DERIVES.with(std::cell::Cell::get)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TelemetryRowKind {
    Metric,
    Text,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TelemetryRow {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    pub(crate) value: SharedString,
    pub(crate) kind: TelemetryRowKind,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TelemetryGroup {
    pub(crate) id: &'static str,
    pub(crate) title: &'static str,
    pub(crate) metrics: Vec<TelemetryRow>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TelemetrySection {
    pub(crate) id: &'static str,
    pub(crate) title: &'static str,
    pub(crate) rows: Vec<TelemetryRow>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TelemetryView {
    pub(crate) primary_groups: Vec<TelemetryGroup>,
    pub(crate) detail_sections: Vec<TelemetrySection>,
}

fn metric(id: &'static str, label: &'static str, value: String) -> TelemetryRow {
    TelemetryRow {
        id,
        label,
        value: SharedString::from(value),
        kind: TelemetryRowKind::Metric,
    }
}

fn text_row(id: &'static str, label: &'static str, value: String) -> TelemetryRow {
    TelemetryRow {
        id,
        label,
        value: SharedString::from(plain_diagnostic_text(&value)),
        kind: TelemetryRowKind::Text,
    }
}

impl TelemetryView {
    pub(crate) fn derive(snapshot: &Snapshot, rendered_fps: Option<f64>) -> Self {
        #[cfg(test)]
        TELEMETRY_VIEW_DERIVES.with(|count| count.set(count.get().saturating_add(1)));
        let diagnostics = snapshot.diagnostics.as_ref();
        let acquisition = diagnostics.map(|value| &value.acquisition);
        let window = acquisition.and_then(|value| value.representative_window.as_ref());
        let recording = diagnostics.map(|value| &value.recording);
        let preview = diagnostics.map(|value| &value.preview);
        let visualization = diagnostics.map(|value| &value.visualization);
        let elapsed = if snapshot.phase == Phase::Idle {
            "Unavailable".to_owned()
        } else {
            ui_design::format_duration(Some(DurationInput::Time(snapshot.elapsed)))
        };
        let dropped_packets = available_dropped_packets(acquisition);
        let event_count = window
            .map(|window| Some(window.total_events))
            .unwrap_or_else(|| acquisition.and_then(|value| value.total_events));
        let event_rate = window
            .map(|window| window.total_rate_hz)
            .or_else(|| acquisition.and_then(|value| value.total_rate_hz));
        let primary_groups = vec![
            TelemetryGroup {
                id: "events",
                title: EVENTS_TITLE,
                metrics: vec![
                    metric(
                        "total-events",
                        if window.is_some() {
                            "Window events"
                        } else {
                            "Total events"
                        },
                        ui_design::format_count(event_count, CountUnit::Events),
                    ),
                    metric(
                        "event-rate",
                        if window.is_some() {
                            "Window rate"
                        } else {
                            "Event rate"
                        },
                        ui_design::format_rate_hz(event_rate),
                    ),
                ],
            },
            TelemetryGroup {
                id: "preview",
                title: PREVIEW_TITLE,
                metrics: vec![
                    metric(
                        "worker-cadence",
                        "Preview rate",
                        format_fps(preview.and_then(|value| value.fps)),
                    ),
                    metric("rendered-cadence", "Display rate", format_fps(rendered_fps)),
                ],
            },
            TelemetryGroup {
                id: "recording",
                title: RECORDING_TITLE,
                metrics: vec![metric(
                    "written-size",
                    "Bytes written",
                    ui_design::format_binary_bytes(recording.and_then(|value| value.bytes_written)),
                )],
            },
        ];
        let detail_sections = vec![
            TelemetrySection {
                id: "session",
                title: SESSION_TITLE,
                rows: vec![metric("session-elapsed", "Elapsed", elapsed)],
            },
            TelemetrySection {
                id: "event-window",
                title: "Representative window",
                rows: vec![
                    metric(
                        "window-total-events",
                        "Window events",
                        ui_design::format_count(
                            window.map(|window| window.total_events),
                            CountUnit::Events,
                        ),
                    ),
                    metric(
                        "window-positive-events",
                        "Window ON events",
                        ui_design::format_count(
                            window.map(|window| window.positive_events),
                            CountUnit::Events,
                        ),
                    ),
                    metric(
                        "window-negative-events",
                        "Window OFF events",
                        ui_design::format_count(
                            window.map(|window| window.negative_events),
                            CountUnit::Events,
                        ),
                    ),
                    metric(
                        "window-duration",
                        "Actual span",
                        ui_design::format_duration(window.map(|window| {
                            DurationInput::Microseconds(u128::from(window.window_duration_us))
                        })),
                    ),
                    metric(
                        "window-rate",
                        "Window rate",
                        ui_design::format_rate_hz(window.map(|window| window.total_rate_hz)),
                    ),
                    metric(
                        "window-bucket-duration",
                        "Bucket width",
                        ui_design::format_duration(window.and_then(|window| {
                            (window.bucket_duration_us > 0).then_some(DurationInput::Microseconds(
                                u128::from(window.bucket_duration_us),
                            ))
                        })),
                    ),
                    metric(
                        "window-bucket-count",
                        "Buckets",
                        ui_design::format_count(
                            window.map(|window| window.buckets.len() as u64),
                            CountUnit::None,
                        ),
                    ),
                ],
            },
            TelemetrySection {
                id: "acquisition",
                title: EVENT_STREAM_TITLE,
                rows: vec![
                    metric(
                        "acquisition-total-events",
                        "Total events",
                        ui_design::format_count(
                            acquisition.and_then(|value| value.total_events),
                            CountUnit::Events,
                        ),
                    ),
                    metric(
                        "acquisition-on-events",
                        "ON events",
                        ui_design::format_count(
                            acquisition.and_then(|value| value.positive_events),
                            CountUnit::Events,
                        ),
                    ),
                    metric(
                        "acquisition-off-events",
                        "OFF events",
                        ui_design::format_count(
                            acquisition.and_then(|value| value.negative_events),
                            CountUnit::Events,
                        ),
                    ),
                    metric(
                        "acquisition-total-rate",
                        "Event rate",
                        ui_design::format_rate_hz(
                            acquisition.and_then(|value| value.total_rate_hz),
                        ),
                    ),
                    metric(
                        "acquisition-on-rate",
                        "ON event rate",
                        ui_design::format_rate_hz(
                            acquisition.and_then(|value| value.positive_rate_hz),
                        ),
                    ),
                    metric(
                        "acquisition-off-rate",
                        "OFF event rate",
                        ui_design::format_rate_hz(
                            acquisition.and_then(|value| value.negative_rate_hz),
                        ),
                    ),
                    metric(
                        "acquisition-delivery-latency",
                        "Delivery latency",
                        ui_design::format_duration(
                            acquisition
                                .and_then(|value| value.delivery_latency_ms)
                                .map(DurationInput::FractionalMilliseconds),
                        ),
                    ),
                    metric(
                        "acquisition-backlog",
                        "Backlog",
                        ui_design::format_count(
                            acquisition.and_then(|value| value.backlog.map(u64::from)),
                            CountUnit::Items,
                        ),
                    ),
                    metric(
                        "acquisition-dropped-packets",
                        "Dropped packets",
                        ui_design::format_count(dropped_packets, CountUnit::Packets),
                    ),
                ],
            },
            TelemetrySection {
                id: "recording",
                title: RECORDING_OUTPUT_TITLE,
                rows: vec![
                    metric(
                        "recording-exact-bytes",
                        "Bytes written",
                        ui_design::format_binary_bytes(
                            recording.and_then(|value| value.bytes_written),
                        ),
                    ),
                    metric(
                        "recording-events-written",
                        "Events written",
                        ui_design::format_count(
                            recording.and_then(|value| value.events_written),
                            CountUnit::Events,
                        ),
                    ),
                    metric(
                        "recording-triggers-written",
                        "Triggers written",
                        ui_design::format_count(
                            recording.and_then(|value| value.triggers_written),
                            CountUnit::Triggers,
                        ),
                    ),
                    metric(
                        "recording-queue-bytes",
                        "Queued bytes",
                        ui_design::format_binary_bytes(
                            recording.and_then(|value| value.queue_bytes),
                        ),
                    ),
                    metric(
                        "recording-finalized",
                        "File finalized",
                        recording.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| if value.finalized { "Yes" } else { "No" }.to_owned(),
                        ),
                    ),
                    text_row(
                        "recording-error",
                        "Error",
                        recording.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| {
                                value
                                    .error
                                    .as_deref()
                                    .unwrap_or("No error reported")
                                    .to_owned()
                            },
                        ),
                    ),
                ],
            },
            TelemetrySection {
                id: "recording-artifacts",
                title: "Recording artifacts",
                rows: vec![
                    metric(
                        "raw-evidence-state",
                        "Raw EVT3",
                        raw_evidence_status(recording.map(|value| &value.raw_evidence)).to_owned(),
                    ),
                    metric(
                        "raw-evidence-bytes",
                        "Raw bytes written",
                        ui_design::format_binary_bytes(
                            recording.and_then(|value| value.raw_evidence.bytes_written),
                        ),
                    ),
                    metric(
                        "raw-evidence-blocks",
                        "Raw blocks written",
                        format!(
                            "{} / {}",
                            ui_design::format_count(
                                recording.and_then(|value| value.raw_evidence.blocks_written),
                                CountUnit::Blocks,
                            ),
                            ui_design::format_count(
                                recording.and_then(|value| value.raw_evidence.blocks_admitted),
                                CountUnit::Blocks,
                            )
                        ),
                    ),
                    metric(
                        "raw-evidence-finalized",
                        "Raw finalized",
                        recording.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| {
                                if value.raw_evidence.finalized {
                                    "Yes"
                                } else {
                                    "No"
                                }
                                .to_owned()
                            },
                        ),
                    ),
                    metric(
                        "derived-mcap-state",
                        "Derived MCAP",
                        derived_mcap_status(recording.map(|value| &value.derived_mcap)).to_owned(),
                    ),
                    metric(
                        "derived-mcap-queue-high-water",
                        "Derived MCAP queue high-water",
                        ui_design::format_binary_bytes(
                            recording.and_then(|value| value.derived_mcap.queue_high_water_bytes),
                        ),
                    ),
                    metric(
                        "derived-mcap-live-failures",
                        "Derived MCAP live failures",
                        ui_design::format_count(
                            recording.and_then(|value| value.derived_mcap.live_failures),
                            CountUnit::Failures,
                        ),
                    ),
                    metric(
                        "derived-mcap-admission-failures",
                        "Derived MCAP admission failures",
                        ui_design::format_count(
                            recording.and_then(|value| value.derived_mcap.admission_failures),
                            CountUnit::Failures,
                        ),
                    ),
                    metric(
                        "derived-mcap-recovery-attempts",
                        "Derived MCAP recovery attempts",
                        recording.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| {
                                ui_design::format_count(
                                    Some(u64::from(value.derived_mcap.recovery_attempts)),
                                    CountUnit::Attempts,
                                )
                            },
                        ),
                    ),
                    metric(
                        "derived-mcap-derivation",
                        "Derived MCAP time",
                        recording.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| {
                                value.derived_mcap.derivation_elapsed_ms.map_or_else(
                                    || "Not derived".to_owned(),
                                    |elapsed| {
                                        ui_design::format_duration(Some(
                                            DurationInput::Milliseconds(elapsed),
                                        ))
                                    },
                                )
                            },
                        ),
                    ),
                    text_row(
                        "raw-evidence-path",
                        "Raw EVT3 file",
                        recording.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| {
                                value
                                    .raw_evidence
                                    .path
                                    .clone()
                                    .unwrap_or_else(|| "Unavailable".to_owned())
                            },
                        ),
                    ),
                    text_row(
                        "derived-mcap-path",
                        "Derived MCAP file",
                        recording.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| {
                                value
                                    .derived_mcap
                                    .path
                                    .clone()
                                    .or_else(|| value.path.clone())
                                    .unwrap_or_else(|| "Unavailable".to_owned())
                            },
                        ),
                    ),
                    text_row(
                        "raw-evidence-error",
                        "Raw EVT3 error",
                        recording.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| {
                                value
                                    .raw_evidence
                                    .error
                                    .clone()
                                    .unwrap_or_else(|| "No error reported".to_owned())
                            },
                        ),
                    ),
                    text_row(
                        "derived-mcap-error",
                        "Derived MCAP error",
                        recording.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| {
                                value
                                    .derived_mcap
                                    .error
                                    .clone()
                                    .unwrap_or_else(|| "No error reported".to_owned())
                            },
                        ),
                    ),
                ],
            },
            TelemetrySection {
                id: "preview",
                title: PREVIEW_PIPELINE_TITLE,
                rows: vec![
                    metric(
                        "preview-worker-cadence",
                        "Preview rate",
                        format_fps(preview.and_then(|value| value.fps)),
                    ),
                    metric(
                        "preview-rendered-cadence",
                        "Display rate",
                        format_fps(rendered_fps),
                    ),
                    metric(
                        "preview-frame-sequence",
                        "Frame sequence",
                        ui_design::format_count(
                            preview.and_then(|value| value.sequence),
                            CountUnit::None,
                        ),
                    ),
                    metric(
                        "preview-accumulation",
                        "Event accumulation",
                        ui_design::format_duration(
                            preview
                                .and_then(|value| value.accumulation_ms)
                                .map(|value| DurationInput::Milliseconds(u64::from(value))),
                        ),
                    ),
                    metric(
                        "preview-state",
                        "State",
                        preview.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| if value.paused { "Paused" } else { "Active" }.to_owned(),
                        ),
                    ),
                    metric(
                        "preview-skipped-batches",
                        "Skipped batches",
                        ui_design::format_count(
                            preview.and_then(|value| value.skipped_batches),
                            CountUnit::Batches,
                        ),
                    ),
                    metric(
                        "preview-processing-time",
                        "Processing time",
                        ui_design::format_duration(
                            preview
                                .and_then(|value| value.processing_ms)
                                .map(DurationInput::FractionalMilliseconds),
                        ),
                    ),
                ],
            },
            TelemetrySection {
                id: "display-adjustment",
                title: DISPLAY_ADJUSTMENT_TITLE,
                rows: display_adjustment_rows(
                    preview.and_then(|value| value.display_adjustment.as_ref()),
                )
                .into_iter()
                .map(|(id, label, value)| metric(id, label, value))
                .collect(),
            },
            TelemetrySection {
                id: "visualization",
                title: VIEWER_TITLE,
                rows: vec![
                    metric(
                        "visualization-state",
                        "State",
                        visualization_status(visualization).to_owned(),
                    ),
                    metric(
                        "visualization-sampled-events",
                        "Sampled events",
                        ui_design::format_count(
                            visualization.and_then(|value| value.sampled_events),
                            CountUnit::Events,
                        ),
                    ),
                    metric(
                        "visualization-skipped-batches",
                        "Skipped batches",
                        ui_design::format_count(
                            visualization.and_then(|value| value.skipped_batches),
                            CountUnit::Batches,
                        ),
                    ),
                    metric(
                        "visualization-queue-bytes",
                        "Queued bytes",
                        ui_design::format_binary_bytes(
                            visualization.and_then(|value| value.queue_bytes),
                        ),
                    ),
                    text_row(
                        "visualization-error",
                        "Error",
                        visualization.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| {
                                value
                                    .error
                                    .as_deref()
                                    .unwrap_or("No error reported")
                                    .to_owned()
                            },
                        ),
                    ),
                ],
            },
        ];
        Self {
            primary_groups,
            detail_sections,
        }
    }
}

pub(crate) fn compact_summary(snapshot: &Snapshot, loop_pass: Option<&str>) -> String {
    let Some(diagnostics) = snapshot.diagnostics.as_ref() else {
        return "Measurements unavailable".into();
    };
    let mut parts = if let Some(window) = diagnostics.acquisition.representative_window.as_ref() {
        vec![
            format!(
                "window {}",
                ui_design::format_count(Some(window.total_events), CountUnit::Events)
            ),
            ui_design::format_rate_hz(Some(window.total_rate_hz)),
        ]
    } else {
        vec![
            format!(
                "session {}",
                ui_design::format_count(diagnostics.acquisition.total_events, CountUnit::Events)
            ),
            ui_design::format_rate_hz(diagnostics.acquisition.total_rate_hz),
        ]
    };
    if let Some(loop_pass) = loop_pass {
        parts.push(loop_pass.to_owned());
    }
    parts.join(" · ")
}

pub(crate) fn compact_summary_parts(summary: &str) -> Vec<SharedString> {
    summary
        .split(['\u{00b7}', '|'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(SharedString::from)
        .collect()
}

pub(crate) fn available_dropped_packets(value: Option<&AcquisitionDiagnostics>) -> Option<u64> {
    value
        .filter(|diagnostics| diagnostics.dropped_packets_available)
        .and_then(|diagnostics| diagnostics.dropped_packets)
}

pub(crate) fn raw_evidence_status(value: Option<&RawEvidenceDiagnostics>) -> &'static str {
    match value.and_then(|diagnostics| diagnostics.phase) {
        Some(wire::RawEvidencePhase::Idle) => "Idle",
        Some(wire::RawEvidencePhase::Recording) => "Recording",
        Some(wire::RawEvidencePhase::Finalizing) => "Finalizing",
        Some(wire::RawEvidencePhase::Complete) => "Complete",
        Some(wire::RawEvidencePhase::Failed) => "Failed",
        None => "Unavailable",
    }
}

pub(crate) fn derived_mcap_status(value: Option<&DerivedMcapDiagnostics>) -> &'static str {
    match value.and_then(|diagnostics| diagnostics.phase) {
        Some(wire::DerivedMcapPhase::Idle) => "Idle",
        Some(wire::DerivedMcapPhase::Live) => "Writing live",
        Some(wire::DerivedMcapPhase::LiveUnavailable) => "Live writer unavailable",
        Some(wire::DerivedMcapPhase::DerivingFromRaw) => "Deriving from raw EVT3",
        Some(wire::DerivedMcapPhase::Complete) => "Complete",
        Some(wire::DerivedMcapPhase::Unavailable) => "Unavailable",
        None => "Unavailable",
    }
}

#[cfg(test)]
pub(crate) fn recording_status(value: Option<&RecordingDiagnostics>) -> &'static str {
    match value.and_then(|diagnostics| diagnostics.phase) {
        Some(wire::RecordingPhase::Idle) => "Not recording",
        Some(wire::RecordingPhase::Starting) => "Starting recording",
        Some(wire::RecordingPhase::Recording) => "Recording",
        Some(wire::RecordingPhase::Flushing) => "Saving recording…",
        Some(wire::RecordingPhase::Completed) => "Recording saved",
        Some(wire::RecordingPhase::Failed) => "Recording failed",
        None => "Recording unavailable",
    }
}

pub(crate) fn visualization_status(value: Option<&VisualizationDiagnostics>) -> &'static str {
    match value.and_then(|diagnostics| diagnostics.phase) {
        Some(wire::VisualizationPhase::Disabled) => "Disabled",
        Some(wire::VisualizationPhase::Connecting) => "Connecting",
        Some(wire::VisualizationPhase::Connected) => "Connected",
        Some(wire::VisualizationPhase::Failed) => "Failed",
        None => "Unavailable",
    }
}

pub(crate) fn format_fps(value: Option<f64>) -> String {
    let Some(value) = value.filter(|value| value.is_finite() && *value >= 0.0) else {
        return "Unavailable".into();
    };
    if value > 0.0 && value < 0.05 {
        return "<0.1 fps".into();
    }
    if value >= 1.0e12 {
        return format!("{value:.2e} fps");
    }
    let rounded = (value * 10.0).round() / 10.0;
    if rounded.fract().abs() < 0.000_001 {
        format!("{rounded:.0} fps")
    } else {
        format!("{rounded:.1} fps")
    }
}

pub(crate) fn display_adjustment_rows(
    adjustment: Option<&DisplayAdjustmentDiagnostics>,
) -> [(&'static str, &'static str, String); 6] {
    let mode_and_preset = adjustment.map_or_else(
        || "Unavailable".into(),
        |value| {
            let mode = match value.mode {
                wire::DisplayMode::Manual => "Manual",
                wire::DisplayMode::Automatic => "Automatic",
            };
            let preset = match value.preset {
                wire::DisplayPreset::Balanced => "Balanced",
                wire::DisplayPreset::Detail => "Detail",
                wire::DisplayPreset::Context => "Context",
            };
            format!("{mode} · {preset}")
        },
    );
    let reason = adjustment.map_or("Unavailable", |value| match value.reason {
        wire::DisplayAdjustmentReason::Unknown => "Unknown",
        wire::DisplayAdjustmentReason::Manual => "Manual window requested",
        wire::DisplayAdjustmentReason::AwaitingStatistics => "Waiting for event-batch statistics",
        wire::DisplayAdjustmentReason::TargetEventCount => "Adjusted to target event count",
        wire::DisplayAdjustmentReason::MinimumWindow => "Limited to preset minimum window",
        wire::DisplayAdjustmentReason::MaximumWindow => "Limited to preset maximum window",
    });
    let evidence = adjustment.map_or("Unavailable", |value| match value.provenance {
        wire::DisplayAdjustmentProvenance::Unknown => "Unknown",
        wire::DisplayAdjustmentProvenance::ApplicationPolicy => "Application display policy",
        wire::DisplayAdjustmentProvenance::EventBatchSensorClock => "Event-batch sensor timestamps",
        wire::DisplayAdjustmentProvenance::ManualRequest => "Operator display request",
    });
    [
        (
            "display-adjustment-policy",
            "Mode and preset",
            mode_and_preset,
        ),
        (
            "display-adjustment-window",
            "Applied window",
            adjustment.map_or_else(
                || "Unavailable".into(),
                |value| {
                    ui_design::format_duration(Some(DurationInput::Milliseconds(u64::from(
                        value.applied_accumulation_ms,
                    ))))
                },
            ),
        ),
        (
            "display-adjustment-reason",
            "Adjustment reason",
            reason.into(),
        ),
        (
            "display-adjustment-evidence",
            "Adjustment source",
            evidence.into(),
        ),
        (
            "display-adjustment-batches",
            "Batches observed",
            ui_design::format_count(
                adjustment
                    .and_then(|value| value.observed_batches)
                    .map(u64::from),
                CountUnit::None,
            ),
        ),
        (
            "display-adjustment-rate",
            "Median batch rate",
            ui_design::format_rate_hz(
                adjustment
                    .and_then(|value| value.median_events_per_us)
                    .map(|value| value * 1_000_000.0),
            ),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture_protocol::{
        AcquisitionDiagnostics, Diagnostics, PreviewDiagnostics, RecordingDiagnostics,
        RepresentativeEventWindowBucketDiagnostics, RepresentativeEventWindowDiagnostics,
        VisualizationDiagnostics,
    };
    use std::time::Duration;

    fn sample(_now: Instant) -> Snapshot {
        Snapshot {
            source: Some(Source::Camera),
            phase: Phase::Running,
            elapsed: Duration::from_millis(500),
            diagnostics: Some(Diagnostics {
                acquisition: AcquisitionDiagnostics {
                    total_events: Some(1_000),
                    total_rate_hz: Some(120_000.0),
                    representative_window: None,
                    ..Default::default()
                },
                recording: RecordingDiagnostics {
                    phase: Some(wire::RecordingPhase::Recording),
                    path: None,
                    bytes_written: Some(4_096),
                    events_written: Some(1_000),
                    triggers_written: Some(0),
                    queue_bytes: Some(0),
                    finalized: false,
                    error: None,
                    error_category: None,
                    outcome: wire::RecordingOutcome::Unknown,
                    raw_evidence: Default::default(),
                    derived_mcap: Default::default(),
                },
                preview: PreviewDiagnostics {
                    sequence: Some(1),
                    fps: Some(30.0),
                    accumulation_ms: Some(50),
                    paused: false,
                    skipped_batches: Some(0),
                    processing_ms: Some(1.2),
                    display_adjustment: None,
                },
                visualization: VisualizationDiagnostics {
                    phase: None,
                    sampled_events: None,
                    skipped_batches: None,
                    queue_bytes: None,
                    error: None,
                },
                piezo: Default::default(),
                session_generation: 0,
                diagnostic_sequence: 0,
            }),
            ..Snapshot::default()
        }
    }

    #[test]
    fn snapshot_update_gate_requires_interval_between_publications() {
        let start = Instant::now();
        let mut gate = SnapshotUpdateGate::default();
        assert!(gate.should_publish(start));
        assert_eq!(gate.last_published_at, Some(start));
        assert!(!gate.should_publish(start + Duration::from_millis(249)));
        assert_eq!(gate.last_published_at, Some(start));
        assert!(gate.should_publish(start + TELEMETRY_SAMPLE_INTERVAL));
        assert_eq!(
            gate.last_published_at,
            Some(start + TELEMETRY_SAMPLE_INTERVAL)
        );
    }

    #[test]
    fn rendered_cadence_reports_rate_only_after_sample_interval() {
        let start = Instant::now();
        let mut sampler = RenderedCadenceSampler::default();
        assert_eq!(sampler.observe(Source::Camera, 1, start), None);
        assert_eq!(
            sampler.observe(Source::Camera, 2, start + Duration::from_millis(100)),
            None
        );
        let rate = sampler
            .observe(Source::Camera, 3, start + TELEMETRY_SAMPLE_INTERVAL)
            .expect("rate after interval");
        assert!((rate - 8.0).abs() < 1e-6);
        assert_eq!(
            sampler.observe(Source::Camera, 3, start + Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn loop_pass_tracker_reports_events_between_wraps() {
        let started = Instant::now();
        let mut tracker = LoopPassTracker::default();
        tracker.observe(true, 1_000, Some(100), started);
        tracker.observe(true, 1_500, Some(140), started + Duration::from_millis(500));
        tracker.observe(
            true,
            1_000,
            Some(160),
            started + Duration::from_millis(1_000),
        );
        let pass = tracker.last_pass.expect("completed pass");
        assert_eq!(pass.events, 60);
        assert!((pass.seconds - 1.0).abs() < 1e-6);
        assert_eq!(
            tracker.summary().expect("loop pass summary"),
            "loop pass 60 events · 60.0 Hz"
        );
        tracker.observe(false, 0, None, started);
        assert!(tracker.summary().is_none());
    }

    #[test]
    fn format_fps_handles_bounded_precision_and_unavailable_values() {
        assert_eq!(format_fps(Some(29.999999999)), "30 fps");
        assert_eq!(format_fps(Some(0.01)), "<0.1 fps");
        assert_eq!(format_fps(Some(0.05)), "0.1 fps");
        assert_eq!(format_fps(Some(f64::NAN)), "Unavailable");
    }

    #[test]
    fn display_adjustment_presents_reported_evidence_and_keeps_missing_statistics_unavailable() {
        assert!(
            display_adjustment_rows(None)
                .iter()
                .all(|(_, _, value)| value == "Unavailable")
        );
        let mut adjustment = DisplayAdjustmentDiagnostics {
            applied_accumulation_ms: 25,
            mode: wire::DisplayMode::Automatic,
            preset: wire::DisplayPreset::Detail,
            reason: wire::DisplayAdjustmentReason::TargetEventCount,
            provenance: wire::DisplayAdjustmentProvenance::EventBatchSensorClock,
            observed_batches: Some(9),
            median_events_per_us: Some(1.25),
        };
        let rows = display_adjustment_rows(Some(&adjustment));
        assert_eq!(
            rows.map(|(_, _, value)| value),
            [
                "Automatic · Detail",
                "25 ms",
                "Adjusted to target event count",
                "Event-batch sensor timestamps",
                "9",
                "1.2 MHz",
            ]
        );
        adjustment.reason = wire::DisplayAdjustmentReason::AwaitingStatistics;
        adjustment.provenance = wire::DisplayAdjustmentProvenance::ApplicationPolicy;
        adjustment.observed_batches = None;
        adjustment.median_events_per_us = None;
        let rows = display_adjustment_rows(Some(&adjustment));
        assert_eq!(
            rows.get(2).expect("reason row").2,
            "Waiting for event-batch statistics"
        );
        assert_eq!(
            rows.get(3).expect("provenance row").2,
            "Application display policy"
        );
        assert_eq!(rows.get(4).expect("observed batches row").2, "Unavailable");
        assert_eq!(rows.get(5).expect("median rate row").2, "Unavailable");
        adjustment.observed_batches = Some(0);
        adjustment.median_events_per_us = Some(0.0);
        let rows = display_adjustment_rows(Some(&adjustment));
        assert_eq!(rows.get(4).expect("observed batches row").2, "0");
        assert_eq!(rows.get(5).expect("median rate row").2, "0 Hz");
    }

    #[test]
    fn dropped_packet_availability_distinguishes_unavailable_zero_and_nonzero() {
        let mut snapshot = sample(Instant::now());
        let acquisition = &mut snapshot
            .diagnostics
            .as_mut()
            .expect("diagnostics fixture")
            .acquisition;
        acquisition.dropped_packets = Some(0);
        assert_eq!(available_dropped_packets(Some(acquisition)), None);
        acquisition.dropped_packets_available = true;
        assert_eq!(available_dropped_packets(Some(acquisition)), Some(0));
        acquisition.dropped_packets = Some(7);
        assert_eq!(available_dropped_packets(Some(acquisition)), Some(7));
    }

    #[test]
    fn rendered_cadence_ignores_duplicate_sequences_and_resets_between_sources() {
        let now = Instant::now();
        let mut sampler = RenderedCadenceSampler::default();
        assert_eq!(sampler.observe(Source::Camera, 1, now), None);
        assert_eq!(sampler.observe(Source::Camera, 1, Instant::now()), None);
        assert_eq!(sampler.observe(Source::Replay, 1, Instant::now()), None);
        assert_eq!(sampler.source, Some(Source::Replay));
        assert_eq!(sampler.last_sequence, Some(1));
    }

    #[test]
    fn publication_key_tracks_prompt_visible_changes_and_ignores_rate_churn() {
        let snapshot = sample(Instant::now());
        let mut changed = snapshot.clone();
        changed.elapsed = Duration::from_secs(9);
        changed
            .diagnostics
            .as_mut()
            .expect("diagnostics fixture")
            .acquisition
            .total_events = Some(5_000);
        changed
            .diagnostics
            .as_mut()
            .expect("diagnostics fixture")
            .preview
            .fps = Some(99.0);
        let published = OwnedPublicationKey::from_snapshot(&snapshot);
        assert!(published.matches_snapshot(&changed));
        changed
            .diagnostics
            .as_mut()
            .expect("diagnostics fixture")
            .preview
            .paused = true;
        assert!(!published.matches_snapshot(&changed));
        let mut materialized = snapshot.clone();
        materialized
            .diagnostics
            .as_mut()
            .expect("diagnostics fixture")
            .recording
            .error = Some("failed".into());
        assert!(!published.matches_snapshot(&materialized));
    }

    #[test]
    fn telemetry_view_builds_primary_groups_and_preserves_row_order() {
        let snapshot = sample(Instant::now());
        let view = TelemetryView::derive(&snapshot, Some(59.5));
        let group_ids: Vec<_> = view.primary_groups.iter().map(|group| group.id).collect();
        assert_eq!(group_ids, ["events", "preview", "recording"]);
        assert_eq!(
            view.primary_groups
                .first()
                .and_then(|group| group.metrics.first())
                .expect("events metric")
                .value
                .as_ref(),
            "1.0 k events"
        );
        assert_eq!(
            view.primary_groups
                .get(1)
                .and_then(|group| group.metrics.get(1))
                .expect("preview fps metric")
                .value
                .as_ref(),
            "59.5 fps"
        );
        let recording = view
            .detail_sections
            .iter()
            .find(|section| section.id == "recording")
            .expect("recording section");
        assert_eq!(recording.rows.len(), 6);
        assert_eq!(
            recording.rows.get(5).expect("recording row 5").kind,
            TelemetryRowKind::Text
        );
        let artifacts = view
            .detail_sections
            .iter()
            .find(|section| section.id == "recording-artifacts")
            .expect("artifacts section");
        assert_eq!(artifacts.rows.len(), 14);
        assert_eq!(
            artifacts.rows.get(9).expect("derived MCAP time row").label,
            "Derived MCAP time"
        );
        assert_eq!(
            artifacts
                .rows
                .get(9)
                .expect("derived MCAP time row")
                .value
                .as_ref(),
            "Not derived"
        );
        assert_eq!(
            compact_summary(&snapshot, None),
            "session 1.0 k events · 120 kHz"
        );
    }

    #[test]
    fn compact_summary_prefers_representative_window_and_includes_loop_pass() {
        let mut snapshot = sample(Instant::now());
        snapshot
            .diagnostics
            .as_mut()
            .expect("diagnostics fixture")
            .acquisition
            .representative_window = Some(RepresentativeEventWindowDiagnostics {
            bucket_duration_us: 200_000,
            window_duration_us: 400_000,
            total_events: 42,
            positive_events: 30,
            negative_events: 12,
            total_rate_hz: 105_000.0,
            positive_rate_hz: 75_000.0,
            negative_rate_hz: 30_000.0,
            buckets: vec![RepresentativeEventWindowBucketDiagnostics {
                start_us: 200_000,
                total_events: 42,
                positive_events: 30,
                negative_events: 12,
            }],
        });
        assert_eq!(
            compact_summary(&snapshot, Some("loop pass 60 events · 60.0 Hz")),
            "window 42 events · 105 kHz · loop pass 60 events · 60.0 Hz"
        );
        assert_eq!(
            compact_summary(&Snapshot::default(), None),
            "Measurements unavailable"
        );
    }
}
