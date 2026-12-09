use crate::{
    capture_protocol::{DisplayAdjustmentDiagnostics, Source, wire},
    process_supervisor::{Phase, Snapshot},
    ui_design::{self, Palette},
};
use gpui::prelude::*;
use gpui::{
    Context, FontWeight, IntoElement, Render, Subscription, TextAlign, Window, div, rems, rgb,
};
use std::time::{Duration, Instant};

pub(crate) const TELEMETRY_SAMPLE_INTERVAL: Duration = Duration::from_millis(250);
const PRIMARY_GROUP_WIDTH_REM: f32 = 18.5;
const PRIMARY_VALUE_COLUMN_WIDTH_REM: f32 = 8.25;
const MEASUREMENTS_TITLE: &str = "Measurements";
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
    last_published_at: Option<Instant>,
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
struct RenderedCadenceSampler {
    source: Option<Source>,
    last_sequence: Option<u64>,
    sample_started_at: Option<Instant>,
    intervals: u64,
}

impl RenderedCadenceSampler {
    fn reset(&mut self, source: Option<Source>) {
        *self = Self {
            source,
            ..Self::default()
        };
    }

    fn observe(&mut self, source: Source, sequence: u64, now: Instant) -> Option<f64> {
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
struct LoopPass {
    events: u64,
    seconds: f64,
}

#[derive(Default)]
struct LoopPassTracker {
    last_cursor_us: Option<u64>,
    pass_start_total: Option<u64>,
    pass_started_at: Option<Instant>,
    last_pass: Option<LoopPass>,
}

impl LoopPassTracker {
    fn observe(&mut self, looping: bool, cursor_us: u64, total_events: Option<u64>, now: Instant) {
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

    fn summary(&self) -> Option<String> {
        let pass = self.last_pass?;
        Some(format!(
            "loop pass {} · {}",
            format_event_count(Some(pass.events)),
            format_event_rate(Some(pass.events as f64 / pass.seconds))
        ))
    }
}

pub(crate) struct TelemetryPanel {
    snapshot: Snapshot,
    snapshot_update_gate: SnapshotUpdateGate,
    rendered_cadence: RenderedCadenceSampler,
    rendered_fps: Option<f64>,
    pending_rendered_fps: Option<f64>,
    loop_pass: LoopPassTracker,
    _appearance_subscription: Subscription,
}

impl TelemetryPanel {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let appearance_subscription = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
        Self {
            snapshot: Snapshot::default(),
            snapshot_update_gate: SnapshotUpdateGate::default(),
            rendered_cadence: RenderedCadenceSampler::default(),
            rendered_fps: None,
            pending_rendered_fps: None,
            loop_pass: LoopPassTracker::default(),
            _appearance_subscription: appearance_subscription,
        }
    }

    pub(crate) fn update_snapshot(&mut self, snapshot: &Snapshot, cx: &mut Context<'_, Self>) {
        let now = Instant::now();
        let prompt_transition = telemetry_state_changed(&self.snapshot, snapshot);
        if snapshot.phase != Phase::Running || snapshot.source != self.snapshot.source {
            self.rendered_cadence.reset(snapshot.source);
            self.pending_rendered_fps = None;
        }
        if let Some(ready) = snapshot.replay_analysis_ready.as_ref() {
            let timeline = &ready.snapshot.timeline;
            self.loop_pass.observe(
                timeline.playback_loop,
                timeline.cursor_us,
                snapshot
                    .diagnostics
                    .as_ref()
                    .and_then(|diagnostics| diagnostics.acquisition.total_events),
                now,
            );
        } else {
            self.loop_pass.observe(false, 0, None, now);
        }
        if prompt_transition || self.snapshot_update_gate.should_publish(now) {
            self.snapshot_update_gate.last_published_at = Some(now);
            self.snapshot = snapshot.clone();
            self.rendered_fps = self.pending_rendered_fps;
            cx.notify();
        }
    }

    pub(crate) fn compact_summary(&self) -> String {
        let Some(diagnostics) = self.snapshot.diagnostics.as_ref() else {
            return "Measurements unavailable".into();
        };
        let mut parts = vec![
            format!(
                "session {}",
                format_event_count(diagnostics.acquisition.total_events)
            ),
            format_event_rate(diagnostics.acquisition.total_rate_hz),
        ];
        if let Some(loop_pass) = self.loop_pass.summary() {
            parts.push(loop_pass);
        }
        parts.join(" · ")
    }

    pub(crate) fn observe_painted_frame(
        &mut self,
        source: Source,
        sequence: u64,
        _cx: &mut Context<'_, Self>,
    ) {
        let now = Instant::now();
        if self.snapshot.phase != Phase::Running || self.snapshot.source != Some(source) {
            return;
        }
        if let Some(rate) = self.rendered_cadence.observe(source, sequence, now) {
            self.pending_rendered_fps = Some(rate);
        }
    }
}

fn telemetry_state_changed(previous: &Snapshot, current: &Snapshot) -> bool {
    if previous.source != current.source || previous.phase != current.phase {
        return true;
    }
    match (&previous.diagnostics, &current.diagnostics) {
        (Some(previous), Some(current)) => {
            previous.recording.phase != current.recording.phase
                || previous.recording.finalized != current.recording.finalized
                || previous.recording.error != current.recording.error
                || previous.recording.raw_evidence.phase != current.recording.raw_evidence.phase
                || previous.recording.raw_evidence.error != current.recording.raw_evidence.error
                || previous.recording.raw_evidence.bytes_written
                    != current.recording.raw_evidence.bytes_written
                || previous.recording.derived_mcap.phase != current.recording.derived_mcap.phase
                || previous.recording.derived_mcap.error != current.recording.derived_mcap.error
                || previous.recording.derived_mcap.queue_high_water_bytes
                    != current.recording.derived_mcap.queue_high_water_bytes
                || previous.recording.derived_mcap.live_failures
                    != current.recording.derived_mcap.live_failures
                || previous.recording.derived_mcap.admission_failures
                    != current.recording.derived_mcap.admission_failures
                || previous.recording.derived_mcap.derivation_elapsed_ms
                    != current.recording.derived_mcap.derivation_elapsed_ms
                || previous.recording.derived_mcap.recovery_attempts
                    != current.recording.derived_mcap.recovery_attempts
                || previous.preview.paused != current.preview.paused
                || previous.visualization.phase != current.visualization.phase
                || previous.visualization.error != current.visualization.error
        }
        (None, None) => false,
        _ => true,
    }
}

impl Render for TelemetryPanel {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = Palette::for_appearance(window.appearance());
        let diagnostics = self.snapshot.diagnostics.as_ref();
        let acquisition = diagnostics.map(|value| &value.acquisition);
        let recording = diagnostics.map(|value| &value.recording);
        let preview = diagnostics.map(|value| &value.preview);
        let visualization = diagnostics.map(|value| &value.visualization);
        let elapsed = if self.snapshot.phase == Phase::Idle {
            "Unavailable".to_owned()
        } else {
            format!("{:.1} s", self.snapshot.elapsed.as_secs_f64())
        };
        let dropped_packets = available_dropped_packets(acquisition);
        let primary_groups = [
            metric_group(
                "events",
                EVENTS_TITLE,
                [
                    (
                        "total-events",
                        "Total events",
                        format_event_count(acquisition.and_then(|value| value.total_events)),
                    ),
                    (
                        "event-rate",
                        "Event rate",
                        format_event_rate(acquisition.and_then(|value| value.total_rate_hz)),
                    ),
                ],
                palette,
            ),
            metric_group(
                "preview",
                PREVIEW_TITLE,
                [
                    (
                        "worker-cadence",
                        "Preview rate",
                        format_fps(preview.and_then(|value| value.fps)),
                    ),
                    (
                        "rendered-cadence",
                        "Display rate",
                        format_fps(self.rendered_fps),
                    ),
                ],
                palette,
            ),
            metric_group(
                "recording",
                RECORDING_TITLE,
                [(
                    "written-size",
                    "Bytes written",
                    format_compact_bytes(recording.and_then(|value| value.bytes_written)),
                )],
                palette,
            ),
        ];
        let detail_sections = [
            detail_section(
                "session",
                SESSION_TITLE,
                [("session-elapsed", "Elapsed", elapsed)],
                palette,
            ),
            detail_section(
                "acquisition",
                EVENT_STREAM_TITLE,
                [
                    (
                        "acquisition-total-events",
                        "Total events",
                        with_unit(
                            format_count(acquisition.and_then(|value| value.total_events)),
                            "events",
                        ),
                    ),
                    (
                        "acquisition-on-events",
                        "ON events",
                        with_unit(
                            format_count(acquisition.and_then(|value| value.positive_events)),
                            "events",
                        ),
                    ),
                    (
                        "acquisition-off-events",
                        "OFF events",
                        with_unit(
                            format_count(acquisition.and_then(|value| value.negative_events)),
                            "events",
                        ),
                    ),
                    (
                        "acquisition-total-rate",
                        "Event rate",
                        format_event_rate(acquisition.and_then(|value| value.total_rate_hz)),
                    ),
                    (
                        "acquisition-on-rate",
                        "ON event rate",
                        format_event_rate(acquisition.and_then(|value| value.positive_rate_hz)),
                    ),
                    (
                        "acquisition-off-rate",
                        "OFF event rate",
                        format_event_rate(acquisition.and_then(|value| value.negative_rate_hz)),
                    ),
                    (
                        "acquisition-delivery-latency",
                        "Delivery latency",
                        format_milliseconds(
                            acquisition.and_then(|value| value.delivery_latency_ms),
                        ),
                    ),
                    (
                        "acquisition-backlog",
                        "Backlog",
                        with_unit(
                            format_count(
                                acquisition.and_then(|value| value.backlog.map(u64::from)),
                            ),
                            "items",
                        ),
                    ),
                    (
                        "acquisition-dropped-packets",
                        "Dropped packets",
                        with_unit(format_count(dropped_packets), "packets"),
                    ),
                ],
                palette,
            ),
            detail_section(
                "recording",
                RECORDING_OUTPUT_TITLE,
                [
                    (
                        "recording-exact-bytes",
                        "Bytes written",
                        with_unit(
                            format_count(recording.and_then(|value| value.bytes_written)),
                            "bytes",
                        ),
                    ),
                    (
                        "recording-events-written",
                        "Events written",
                        with_unit(
                            format_count(recording.and_then(|value| value.events_written)),
                            "events",
                        ),
                    ),
                    (
                        "recording-triggers-written",
                        "Triggers written",
                        with_unit(
                            format_count(recording.and_then(|value| value.triggers_written)),
                            "triggers",
                        ),
                    ),
                    (
                        "recording-queue-bytes",
                        "Queued bytes",
                        with_unit(
                            format_count(recording.and_then(|value| value.queue_bytes)),
                            "bytes",
                        ),
                    ),
                    (
                        "recording-finalized",
                        "File finalized",
                        recording.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| if value.finalized { "Yes" } else { "No" }.to_owned(),
                        ),
                    ),
                ],
                palette,
            )
            .child(detail_text_row(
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
                palette,
            )),
            detail_section(
                "recording-artifacts",
                "Recording artifacts",
                [
                    (
                        "raw-evidence-state",
                        "Raw EVT3",
                        raw_evidence_status(recording.map(|value| &value.raw_evidence)).to_owned(),
                    ),
                    (
                        "raw-evidence-bytes",
                        "Raw bytes written",
                        with_unit(
                            format_count(
                                recording.and_then(|value| value.raw_evidence.bytes_written),
                            ),
                            "bytes",
                        ),
                    ),
                    (
                        "raw-evidence-blocks",
                        "Raw blocks written",
                        format!(
                            "{} / {}",
                            format_count(
                                recording.and_then(|value| value.raw_evidence.blocks_written)
                            ),
                            format_count(
                                recording.and_then(|value| value.raw_evidence.blocks_admitted)
                            )
                        ),
                    ),
                    (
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
                    (
                        "derived-mcap-state",
                        "Derived MCAP",
                        derived_mcap_status(recording.map(|value| &value.derived_mcap)).to_owned(),
                    ),
                    (
                        "derived-mcap-queue-high-water",
                        "Derived MCAP queue high-water",
                        with_unit(
                            format_count(
                                recording
                                    .and_then(|value| value.derived_mcap.queue_high_water_bytes),
                            ),
                            "bytes",
                        ),
                    ),
                    (
                        "derived-mcap-live-failures",
                        "Derived MCAP live failures",
                        format_count(recording.and_then(|value| value.derived_mcap.live_failures)),
                    ),
                    (
                        "derived-mcap-admission-failures",
                        "Derived MCAP admission failures",
                        format_count(
                            recording.and_then(|value| value.derived_mcap.admission_failures),
                        ),
                    ),
                    (
                        "derived-mcap-recovery-attempts",
                        "Derived MCAP recovery attempts",
                        recording.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| value.derived_mcap.recovery_attempts.to_string(),
                        ),
                    ),
                    (
                        "derived-mcap-derivation",
                        "Derived MCAP time",
                        recording.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| {
                                value.derived_mcap.derivation_elapsed_ms.map_or_else(
                                    || "Not derived".to_owned(),
                                    |elapsed| format!("{elapsed} ms"),
                                )
                            },
                        ),
                    ),
                ],
                palette,
            )
            .child(detail_text_row(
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
                palette,
            ))
            .child(detail_text_row(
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
                palette,
            ))
            .child(detail_text_row(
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
                palette,
            ))
            .child(detail_text_row(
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
                palette,
            )),
            detail_section(
                "preview",
                PREVIEW_PIPELINE_TITLE,
                [
                    (
                        "preview-worker-cadence",
                        "Preview rate",
                        format_fps(preview.and_then(|value| value.fps)),
                    ),
                    (
                        "preview-rendered-cadence",
                        "Display rate",
                        format_fps(self.rendered_fps),
                    ),
                    (
                        "preview-frame-sequence",
                        "Frame sequence",
                        format_count(preview.and_then(|value| value.sequence)),
                    ),
                    (
                        "preview-accumulation",
                        "Event accumulation",
                        preview.and_then(|value| value.accumulation_ms).map_or_else(
                            || "Unavailable".to_owned(),
                            |value| format!("{value} ms"),
                        ),
                    ),
                    (
                        "preview-state",
                        "State",
                        preview.map_or_else(
                            || "Unavailable".to_owned(),
                            |value| if value.paused { "Paused" } else { "Active" }.to_owned(),
                        ),
                    ),
                    (
                        "preview-skipped-batches",
                        "Skipped batches",
                        with_unit(
                            format_count(preview.and_then(|value| value.skipped_batches)),
                            "batches",
                        ),
                    ),
                    (
                        "preview-processing-time",
                        "Processing time",
                        format_milliseconds(preview.and_then(|value| value.processing_ms)),
                    ),
                ],
                palette,
            ),
            detail_section(
                "display-adjustment",
                DISPLAY_ADJUSTMENT_TITLE,
                display_adjustment_rows(
                    preview.and_then(|value| value.display_adjustment.as_ref()),
                ),
                palette,
            ),
            detail_section(
                "visualization",
                VIEWER_TITLE,
                [
                    (
                        "visualization-state",
                        "State",
                        visualization_status(visualization).to_owned(),
                    ),
                    (
                        "visualization-sampled-events",
                        "Sampled events",
                        with_unit(
                            format_count(visualization.and_then(|value| value.sampled_events)),
                            "events",
                        ),
                    ),
                    (
                        "visualization-skipped-batches",
                        "Skipped batches",
                        with_unit(
                            format_count(visualization.and_then(|value| value.skipped_batches)),
                            "batches",
                        ),
                    ),
                    (
                        "visualization-queue-bytes",
                        "Queued bytes",
                        with_unit(
                            format_count(visualization.and_then(|value| value.queue_bytes)),
                            "bytes",
                        ),
                    ),
                ],
                palette,
            )
            .child(detail_text_row(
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
                palette,
            )),
        ];
        div()
            .id("telemetry-panel")
            .debug_selector(|| "telemetry-panel".to_owned())
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .bg(rgb(palette.surface))
            .border(rems(0.0625))
            .border_color(rgb(palette.border))
            .rounded_lg()
            .text_color(rgb(palette.text))
            .child(
                div()
                    .id("telemetry-panel-title")
                    .debug_selector(|| "telemetry-panel-title".to_owned())
                    .role(gpui::Role::Heading)
                    .aria_level(2)
                    .aria_label(MEASUREMENTS_TITLE)
                    .text_size(gpui::rems(ui_design::SECTION_TEXT_REM))
                    .line_height(gpui::rems(ui_design::SECTION_LINE_HEIGHT_REM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(MEASUREMENTS_TITLE),
            )
            .child(
                div()
                    .id("telemetry-primary-groups")
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap_4()
                    .justify_center()
                    .children(primary_groups),
            )
            .child(
                div()
                    .id("telemetry-measurements")
                    .debug_selector(|| "telemetry-measurements".to_owned())
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .id("telemetry-detail-groups")
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_wrap()
                            .items_start()
                            .gap_4()
                            .justify_center()
                            .children(detail_sections),
                    ),
            )
    }
}

fn available_dropped_packets(
    value: Option<&crate::capture_protocol::AcquisitionDiagnostics>,
) -> Option<u64> {
    value
        .filter(|diagnostics| diagnostics.dropped_packets_available)
        .and_then(|diagnostics| diagnostics.dropped_packets)
}

fn raw_evidence_status(
    value: Option<&crate::capture_protocol::RawEvidenceDiagnostics>,
) -> &'static str {
    match value.and_then(|diagnostics| diagnostics.phase) {
        Some(crate::capture_protocol::wire::RawEvidencePhase::Idle) => "Idle",
        Some(crate::capture_protocol::wire::RawEvidencePhase::Recording) => "Recording",
        Some(crate::capture_protocol::wire::RawEvidencePhase::Finalizing) => "Finalizing",
        Some(crate::capture_protocol::wire::RawEvidencePhase::Complete) => "Complete",
        Some(crate::capture_protocol::wire::RawEvidencePhase::Failed) => "Failed",
        Some(_) | None => "Unavailable",
    }
}

fn derived_mcap_status(
    value: Option<&crate::capture_protocol::DerivedMcapDiagnostics>,
) -> &'static str {
    match value.and_then(|diagnostics| diagnostics.phase) {
        Some(crate::capture_protocol::wire::DerivedMcapPhase::Idle) => "Idle",
        Some(crate::capture_protocol::wire::DerivedMcapPhase::Live) => "Writing live",
        Some(crate::capture_protocol::wire::DerivedMcapPhase::LiveUnavailable) => {
            "Live writer unavailable"
        }
        Some(crate::capture_protocol::wire::DerivedMcapPhase::DerivingFromRaw) => {
            "Deriving from raw EVT3"
        }
        Some(crate::capture_protocol::wire::DerivedMcapPhase::Complete) => "Complete",
        Some(crate::capture_protocol::wire::DerivedMcapPhase::Unavailable) => "Unavailable",
        Some(_) | None => "Unavailable",
    }
}

#[cfg(test)]
fn recording_status(value: Option<&crate::capture_protocol::RecordingDiagnostics>) -> &'static str {
    match value.and_then(|diagnostics| diagnostics.phase) {
        Some(crate::capture_protocol::wire::RecordingPhase::Idle) => "Not recording",
        Some(crate::capture_protocol::wire::RecordingPhase::Starting) => "Starting recording",
        Some(crate::capture_protocol::wire::RecordingPhase::Recording) => "Recording",
        Some(crate::capture_protocol::wire::RecordingPhase::Flushing) => "Saving recording…",
        Some(crate::capture_protocol::wire::RecordingPhase::Completed) => "Recording saved",
        Some(crate::capture_protocol::wire::RecordingPhase::Failed) => "Recording failed",
        Some(_) | None => "Recording unavailable",
    }
}

fn visualization_status(
    value: Option<&crate::capture_protocol::VisualizationDiagnostics>,
) -> &'static str {
    match value.and_then(|diagnostics| diagnostics.phase) {
        Some(crate::capture_protocol::wire::VisualizationPhase::Disabled) => "Disabled",
        Some(crate::capture_protocol::wire::VisualizationPhase::Connecting) => "Connecting",
        Some(crate::capture_protocol::wire::VisualizationPhase::Connected) => "Connected",
        Some(crate::capture_protocol::wire::VisualizationPhase::Failed) => "Failed",
        Some(_) | None => "Unavailable",
    }
}

fn with_unit(value: String, unit: &str) -> String {
    if value == "Unavailable" {
        value
    } else if value == "1" {
        format!("{value} {}", unit.strip_suffix('s').unwrap_or(unit))
    } else {
        format!("{value} {unit}")
    }
}

fn format_compact_count(value: Option<u64>) -> String {
    let Some(value) = value else {
        return "Unavailable".into();
    };
    const UNITS: [(u64, &str); 6] = [
        (1_000, "k"),
        (1_000_000, "M"),
        (1_000_000_000, "G"),
        (1_000_000_000_000, "T"),
        (1_000_000_000_000_000, "P"),
        (1_000_000_000_000_000_000, "E"),
    ];
    format_compact_magnitude(value, &UNITS)
}

fn format_event_count(value: Option<u64>) -> String {
    with_unit(format_compact_count(value), "events")
}

fn format_compact_bytes(value: Option<u64>) -> String {
    let Some(value) = value else {
        return "Unavailable".into();
    };
    const UNITS: [(u64, &str); 6] = [
        (1_000, "kB"),
        (1_000_000, "MB"),
        (1_000_000_000, "GB"),
        (1_000_000_000_000, "TB"),
        (1_000_000_000_000_000, "PB"),
        (1_000_000_000_000_000_000, "EB"),
    ];
    if value < 1_000 {
        return format!("{value} B");
    }
    format_compact_magnitude(value, &UNITS)
}

fn format_compact_magnitude(value: u64, units: &[(u64, &str)]) -> String {
    if value < 1_000 {
        return format_count(Some(value));
    }
    let mut unit_index = 0;
    for (index, (threshold, _)) in units.iter().enumerate() {
        if value >= *threshold {
            unit_index = index;
        } else {
            break;
        }
    }
    let scaled = value as f64 / units[unit_index].0 as f64;
    if scaled >= 999.5 && unit_index + 1 < units.len() {
        unit_index += 1;
    }
    let scaled = value as f64 / units[unit_index].0 as f64;
    if scaled >= 100.0 {
        format!("{scaled:.0} {}", units[unit_index].1)
    } else {
        format!("{scaled:.1} {}", units[unit_index].1)
    }
}

fn format_count(value: Option<u64>) -> String {
    let Some(value) = value else {
        return "Unavailable".into();
    };
    let digits = value.to_string();
    let first_group = digits.len() % 3;
    let mut output = String::with_capacity(digits.len() + digits.len() / 3);
    if first_group != 0 {
        output.push_str(&digits[..first_group]);
    }
    for group in digits.as_bytes()[first_group..].chunks(3) {
        if !output.is_empty() {
            output.push(',');
        }
        output.push_str(std::str::from_utf8(group).expect("decimal digits are UTF-8"));
    }
    output
}

fn format_event_rate(value: Option<f64>) -> String {
    let Some(value) = value.filter(|value| value.is_finite() && *value >= 0.0) else {
        return "Unavailable".into();
    };
    if value == 0.0 {
        return "0 Hz".into();
    }
    if value < 0.05 {
        return "<0.1 Hz".into();
    }
    if value >= 1.0e15 {
        return format!("{value:.2e} Hz");
    }
    const UNITS: [(f64, &str); 5] = [
        (1.0, "Hz"),
        (1.0e3, "kHz"),
        (1.0e6, "MHz"),
        (1.0e9, "GHz"),
        (1.0e12, "THz"),
    ];
    let mut unit_index = 0;
    for (index, (threshold, _)) in UNITS.iter().enumerate() {
        if value >= *threshold {
            unit_index = index;
        } else {
            break;
        }
    }
    if value / UNITS[unit_index].0 >= 999.5 && unit_index + 1 < UNITS.len() {
        unit_index += 1;
    }
    let scaled = value / UNITS[unit_index].0;
    if scaled >= 100.0 {
        format!("{scaled:.0} {}", UNITS[unit_index].1)
    } else {
        format!("{scaled:.1} {}", UNITS[unit_index].1)
    }
}

fn format_milliseconds(value: Option<f64>) -> String {
    let Some(value) = value.filter(|value| value.is_finite() && *value >= 0.0) else {
        return "Unavailable".into();
    };
    if value > 0.0 && value < 0.005 {
        return "<0.01 ms".into();
    }
    if value >= 1.0e12 {
        return format!("{value:.2e} ms");
    }
    let rounded = (value * 100.0).round() / 100.0;
    if rounded.fract().abs() < 0.000_001 {
        format!("{rounded:.0} ms")
    } else if (rounded * 10.0).fract().abs() < 0.000_001 {
        format!("{rounded:.1} ms")
    } else {
        format!("{rounded:.2} ms")
    }
}

fn format_fps(value: Option<f64>) -> String {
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

fn metric_group<const N: usize>(
    id: &'static str,
    title: &'static str,
    metrics: [(&'static str, &'static str, String); N],
    palette: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(gpui::ElementId::Name(
            format!("telemetry-group-{id}").into(),
        ))
        .debug_selector(|| format!("telemetry-group-{id}"))
        .role(gpui::Role::Group)
        .aria_label(title)
        .w(rems(PRIMARY_GROUP_WIDTH_REM))
        .min_w(rems(15.5))
        .flex_initial()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .children(
            metrics
                .into_iter()
                .map(|(metric_id, label, value)| metric_cell(metric_id, label, value, palette)),
        )
}

fn metric_cell(
    id: &'static str,
    label: &'static str,
    value: String,
    palette: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(gpui::ElementId::Name(
            format!("telemetry-metric-{id}").into(),
        ))
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            div()
                .id(gpui::ElementId::Name(
                    format!("telemetry-label-{id}").into(),
                ))
                .debug_selector(|| format!("telemetry-label-{id}"))
                .flex_1()
                .min_w_0()
                .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(palette.secondary))
                .child(label),
        )
        .child(metric_value(id, value, palette))
}

fn metric_value(id: &'static str, value: String, palette: Palette) -> gpui::Stateful<gpui::Div> {
    div()
        .id(gpui::ElementId::Name(
            format!("telemetry-value-{id}").into(),
        ))
        .debug_selector(|| format!("telemetry-value-{id}"))
        .w(rems(PRIMARY_VALUE_COLUMN_WIDTH_REM))
        .min_w(rems(PRIMARY_VALUE_COLUMN_WIDTH_REM))
        .flex_shrink_0()
        .font_family(ui_design::METRIC_FONT_FAMILY)
        .text_size(gpui::rems(ui_design::BODY_TEXT_REM))
        .line_height(gpui::rems(ui_design::BODY_LINE_HEIGHT_REM))
        .font_weight(FontWeight::MEDIUM)
        .text_align(TextAlign::Right)
        .text_color(rgb(palette.text))
        .child(value)
}

fn display_adjustment_rows(
    adjustment: Option<&DisplayAdjustmentDiagnostics>,
) -> [(&'static str, &'static str, String); 6] {
    let mode_and_preset = adjustment.map_or_else(
        || "Unavailable".into(),
        |value| {
            let mode = match value.mode {
                wire::DisplayMode::Manual => "Manual",
                wire::DisplayMode::Automatic => "Automatic",
                _ => "Unknown mode",
            };
            let preset = match value.preset {
                wire::DisplayPreset::Balanced => "Balanced",
                wire::DisplayPreset::Detail => "Detail",
                wire::DisplayPreset::Context => "Context",
                _ => "Unknown preset",
            };
            format!("{mode} · {preset}")
        },
    );
    let reason = adjustment.map_or("Unavailable", |value| match value.reason {
        wire::DisplayAdjustmentReason::Manual => "Manual window requested",
        wire::DisplayAdjustmentReason::AwaitingStatistics => "Waiting for event-batch statistics",
        wire::DisplayAdjustmentReason::TargetEventCount => "Adjusted to target event count",
        wire::DisplayAdjustmentReason::MinimumWindow => "Limited to preset minimum window",
        wire::DisplayAdjustmentReason::MaximumWindow => "Limited to preset maximum window",
        _ => "Unknown",
    });
    let evidence = adjustment.map_or("Unavailable", |value| match value.provenance {
        wire::DisplayAdjustmentProvenance::ApplicationPolicy => "Application display policy",
        wire::DisplayAdjustmentProvenance::EventBatchSensorClock => "Event-batch sensor timestamps",
        wire::DisplayAdjustmentProvenance::ManualRequest => "Operator display request",
        _ => "Unknown",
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
                |value| format!("{} ms", value.applied_accumulation_ms),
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
            format_count(
                adjustment
                    .and_then(|value| value.observed_batches)
                    .map(u64::from),
            ),
        ),
        (
            "display-adjustment-rate",
            "Median batch rate",
            format_event_rate(
                adjustment
                    .and_then(|value| value.median_events_per_us)
                    .map(|value| value * 1_000_000.0),
            ),
        ),
    ]
}

fn detail_section<const N: usize>(
    id: &'static str,
    title: &'static str,
    rows: [(&'static str, &'static str, String); N],
    palette: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(gpui::ElementId::Name(
            format!("telemetry-detail-section-{id}").into(),
        ))
        .debug_selector(|| format!("telemetry-detail-section-{id}"))
        .role(gpui::Role::Group)
        .aria_label(title)
        .flex_1()
        .min_w(rems(14.375))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .children(
            rows.into_iter()
                .map(|(row_id, label, value)| detail_row(row_id, label, value, palette)),
        )
}

fn detail_row(
    id: &'static str,
    label: &'static str,
    value: String,
    palette: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(gpui::ElementId::Name(
            format!("telemetry-detail-row-{id}").into(),
        ))
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(palette.secondary))
                .child(label),
        )
        .child(
            div()
                .id(gpui::ElementId::Name(
                    format!("telemetry-detail-value-{id}").into(),
                ))
                .debug_selector(|| format!("telemetry-detail-value-{id}"))
                .w_full()
                .min_w_0()
                .font_family(ui_design::METRIC_FONT_FAMILY)
                .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .text_align(TextAlign::Right)
                .text_color(rgb(palette.text))
                .child(value),
        )
}

fn detail_text_row(
    id: &'static str,
    label: &'static str,
    value: String,
    palette: Palette,
) -> gpui::Stateful<gpui::Div> {
    let value = crate::session_diagnostics::plain_diagnostic_text(&value);
    div()
        .id(gpui::ElementId::Name(
            format!("telemetry-detail-row-{id}").into(),
        ))
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(palette.secondary))
                .child(label),
        )
        .child(
            div()
                .id(gpui::ElementId::Name(
                    format!("telemetry-detail-value-{id}").into(),
                ))
                .debug_selector(|| format!("telemetry-detail-value-{id}"))
                .w_full()
                .min_w_0()
                .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                .max_h(rems(6.0))
                .overflow_y_scroll()
                .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(palette.text))
                .child(value),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture_protocol::{
        AcquisitionDiagnostics, Diagnostics, PreviewDiagnostics, RecordingDiagnostics,
        VisualizationDiagnostics, wire,
    };
    use gpui::{AppContext, Entity, TestAppContext};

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
        assert_eq!(tracker.summary().unwrap(), "loop pass 60 events · 60.0 Hz");
        tracker.observe(false, 0, None, started);
        assert!(tracker.summary().is_none());
    }

    struct TelemetryHost {
        panel: Entity<TelemetryPanel>,
        focus_handle: gpui::FocusHandle,
    }

    impl TelemetryHost {
        fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
            let focus_handle = cx.focus_handle();
            focus_handle.focus(window, cx);
            Self {
                panel: cx.new(|cx| TelemetryPanel::new(window, cx)),
                focus_handle,
            }
        }
    }

    impl Render for TelemetryHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
            div()
                .id("telemetry-test-host")
                .track_focus(&self.focus_handle)
                .tab_group()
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
                .w_full()
                .child(self.panel.clone())
        }
    }

    fn running_telemetry_snapshot() -> Snapshot {
        Snapshot {
            source: Some(Source::Camera),
            phase: Phase::Running,
            diagnostics: Some(Diagnostics {
                acquisition: AcquisitionDiagnostics {
                    sensor_clock_us: Some(1000),
                    total_events: Some(1000),
                    positive_events: Some(600),
                    negative_events: Some(400),
                    total_rate_hz: Some(120_000.0),
                    positive_rate_hz: Some(72_000.0),
                    negative_rate_hz: Some(48_000.0),
                    backlog: Some(0),
                    dropped_packets: None,
                    dropped_packets_available: false,
                    delivery_latency_ms: Some(3.5),
                    driver_status_available: true,
                },
                recording: RecordingDiagnostics {
                    phase: Some(wire::RecordingPhase::Recording),
                    path: None,
                    bytes_written: Some(4096),
                    events_written: Some(1000),
                    triggers_written: Some(0),
                    queue_bytes: Some(0),
                    finalized: false,
                    error: None,
                    outcome: wire::RecordingOutcome::Unknown,
                    raw_evidence: Default::default(),
                    derived_mcap: Default::default(),
                },
                preview: PreviewDiagnostics {
                    display_adjustment: None,
                    sequence: Some(1),
                    fps: Some(30.0),
                    accumulation_ms: Some(50),
                    paused: false,
                    skipped_batches: Some(0),
                    processing_ms: Some(1.2),
                },
                visualization: VisualizationDiagnostics {
                    phase: None,
                    sampled_events: None,
                    skipped_batches: None,
                    queue_bytes: None,
                    error: None,
                },
                session_generation: 0,
                diagnostic_sequence: 0,
                piezo: Default::default(),
            }),
            ..Snapshot::default()
        }
    }

    #[gpui::test]
    fn unrecognized_wire_statuses_remain_unavailable(_cx: &mut TestAppContext) {
        let mut diagnostics = running_telemetry_snapshot().diagnostics.unwrap();
        for raw in 6..=u8::MAX {
            diagnostics.recording.phase = Some(wire::RecordingPhase(raw));
            assert_eq!(
                recording_status(Some(&diagnostics.recording)),
                "Recording unavailable"
            );
        }
        for raw in 4..=u8::MAX {
            diagnostics.visualization.phase = Some(wire::VisualizationPhase(raw));
            assert_eq!(
                visualization_status(Some(&diagnostics.visualization)),
                "Unavailable"
            );
        }
        diagnostics.recording.phase = None;
        diagnostics.visualization.phase = None;
        assert_eq!(
            recording_status(Some(&diagnostics.recording)),
            "Recording unavailable"
        );
        assert_eq!(
            visualization_status(Some(&diagnostics.visualization)),
            "Unavailable"
        );
        assert_eq!(recording_status(None), "Recording unavailable");
        assert_eq!(visualization_status(None), "Unavailable");
        diagnostics.recording.phase = Some(wire::RecordingPhase::Recording);
        diagnostics.visualization.phase = Some(wire::VisualizationPhase::Connected);
        assert_eq!(recording_status(Some(&diagnostics.recording)), "Recording");
        assert_eq!(
            visualization_status(Some(&diagnostics.visualization)),
            "Connected"
        );
    }

    #[gpui::test]
    fn parent_redraws_cannot_publish_unthrottled_snapshot_or_paint_values(cx: &mut TestAppContext) {
        let (host, cx) = cx.add_window_view(TelemetryHost::new);
        let panel = host.update(cx, |host, _| host.panel.clone());
        let mut incoming = running_telemetry_snapshot();
        panel.update(cx, |panel, cx| panel.update_snapshot(&incoming, cx));
        let mut suppressed_redraws = 0;
        for sequence in 2..34 {
            let before = panel.update(cx, |panel, _| {
                (
                    panel.snapshot_update_gate.last_published_at.unwrap(),
                    panel.snapshot.diagnostics.clone(),
                    panel.rendered_fps,
                )
            });
            incoming.elapsed += Duration::from_millis(1);
            let diagnostics = incoming.diagnostics.as_mut().unwrap();
            diagnostics.acquisition.total_events = Some(sequence * 1000);
            diagnostics.preview.sequence = Some(sequence);
            diagnostics.preview.fps = Some(30.0 + sequence as f64);
            panel.update(cx, |panel, cx| {
                panel.observe_painted_frame(Source::Camera, sequence, cx);
                panel.update_snapshot(&incoming, cx);
            });
            host.update(cx, |_, cx| cx.notify());
            cx.update(|window, app| window.draw(app).clear(app));
            panel.update(cx, |panel, _| {
                let published_at = panel.snapshot_update_gate.last_published_at.unwrap();
                if published_at == before.0 {
                    suppressed_redraws += 1;
                    assert_eq!(panel.snapshot.diagnostics, before.1);
                    assert_eq!(panel.rendered_fps, before.2);
                } else {
                    assert!(published_at.duration_since(before.0) >= TELEMETRY_SAMPLE_INTERVAL);
                    assert_eq!(panel.snapshot.diagnostics, incoming.diagnostics);
                }
            });
        }
        assert!(suppressed_redraws > 1);
    }

    #[gpui::test]
    fn compact_summary_tracks_only_the_published_snapshot(cx: &mut TestAppContext) {
        let (panel, cx) = cx.add_window_view(TelemetryPanel::new);
        assert_eq!(
            panel.update(cx, |panel, _| panel.compact_summary()),
            "Measurements unavailable"
        );

        let mut incoming = running_telemetry_snapshot();
        panel.update(cx, |panel, cx| panel.update_snapshot(&incoming, cx));
        let published = "session 1.0 k events · 120 kHz";
        assert_eq!(
            panel.update(cx, |panel, _| panel.compact_summary()),
            published
        );

        let acquisition = &mut incoming.diagnostics.as_mut().unwrap().acquisition;
        acquisition.total_events = Some(2000);
        acquisition.total_rate_hz = Some(42.6);
        acquisition.dropped_packets = Some(0);
        acquisition.dropped_packets_available = true;
        panel.update(cx, |panel, _| {
            panel.snapshot_update_gate.last_published_at = Some(Instant::now());
        });
        panel.update(cx, |panel, cx| {
            panel.update_snapshot(&incoming, cx);
            assert_eq!(panel.compact_summary(), published);
        });

        panel.update(cx, |panel, _| {
            panel.snapshot_update_gate.last_published_at =
                Some(Instant::now() - TELEMETRY_SAMPLE_INTERVAL);
        });
        panel.update(cx, |panel, cx| {
            panel.update_snapshot(&incoming, cx);
            assert_eq!(panel.compact_summary(), "session 2.0 k events · 42.6 Hz");
        });
    }

    #[gpui::test]
    fn telemetry_publishes_pause_failure_and_final_recording_counts_immediately(
        cx: &mut TestAppContext,
    ) {
        let (panel, cx) = cx.add_window_view(TelemetryPanel::new);
        let mut incoming = running_telemetry_snapshot();
        panel.update(cx, |panel, cx| panel.update_snapshot(&incoming, cx));
        incoming.diagnostics.as_mut().unwrap().preview.paused = true;
        panel.update(cx, |panel, cx| {
            panel.update_snapshot(&incoming, cx);
            assert!(panel.snapshot.diagnostics.as_ref().unwrap().preview.paused);
        });
        let recording = &mut incoming.diagnostics.as_mut().unwrap().recording;
        recording.phase = Some(wire::RecordingPhase::Failed);
        recording.error = Some("Synthetic recording failure".into());
        recording.bytes_written = Some(8192);
        panel.update(cx, |panel, cx| {
            panel.update_snapshot(&incoming, cx);
            assert_eq!(panel.snapshot.diagnostics, incoming.diagnostics);
        });
        let recording = &mut incoming.diagnostics.as_mut().unwrap().recording;
        recording.phase = Some(wire::RecordingPhase::Completed);
        recording.error = None;
        recording.bytes_written = Some(16_384);
        recording.events_written = Some(4096);
        recording.finalized = true;
        panel.update(cx, |panel, cx| {
            panel.update_snapshot(&incoming, cx);
            assert_eq!(panel.snapshot.diagnostics, incoming.diagnostics);
        });
        incoming.phase = Phase::Completed;
        incoming.elapsed = Duration::from_secs(10);
        panel.update(cx, |panel, cx| {
            panel.update_snapshot(&incoming, cx);
            assert_eq!(panel.snapshot.phase, Phase::Completed);
            assert_eq!(panel.snapshot.elapsed, incoming.elapsed);
        });
        cx.update(|window, app| window.draw(app).clear(app));
    }

    #[test]
    fn event_rates_latency_counts_and_sizes_have_bounded_human_precision() {
        assert_eq!(format_event_rate(Some(49_510.15149711045)), "49.5 kHz");
        assert_eq!(format_event_rate(Some(1_000_000.0)), "1.0 MHz");
        assert_eq!(format_event_rate(Some(1_725_900.0)), "1.7 MHz");
        assert_eq!(format_event_rate(Some(1_000_000_000.0)), "1.0 GHz");
        assert_eq!(format_event_rate(Some(999_499.0)), "999 kHz");
        assert_eq!(format_event_rate(Some(999_500.0)), "1.0 MHz");
        assert_eq!(format_event_rate(Some(0.2)), "0.2 Hz");
        assert_eq!(format_event_rate(Some(0.0)), "0 Hz");
        assert_eq!(format_event_rate(Some(999_999.9)), "1.0 MHz");
        assert_eq!(format_event_rate(Some(1.0e15)), "1.00e15 Hz");
        assert_eq!(format_milliseconds(Some(3.6294169999999997)), "3.63 ms");
        assert_eq!(format_milliseconds(Some(0.001)), "<0.01 ms");
        assert_eq!(format_milliseconds(Some(0.005)), "0.01 ms");
        assert_eq!(format_milliseconds(Some(0.0)), "0 ms");
        assert_eq!(format_fps(Some(29.999999999)), "30 fps");
        assert_eq!(format_fps(Some(0.01)), "<0.1 fps");
        assert_eq!(format_fps(Some(0.05)), "0.1 fps");
        assert_eq!(format_count(Some(0)), "0");
        assert_eq!(format_count(Some(u64::MAX)), "18,446,744,073,709,551,615");
        assert_eq!(format_event_count(Some(1)), "1 event");
        assert_eq!(format_event_count(Some(77_285_423)), "77.3 M events");
        assert_eq!(format_event_count(Some(999_499_999)), "999 M events");
        assert_eq!(format_event_count(Some(999_500_000)), "1.0 G events");
        assert_eq!(format_event_count(Some(1_000_000_000)), "1.0 G events");
        assert_eq!(format_event_count(Some(u64::MAX)), "18.4 E events");
        assert_eq!(with_unit("1".into(), "bytes"), "1 byte");
        assert_eq!(with_unit("2".into(), "bytes"), "2 bytes");
        assert_eq!(format_compact_count(Some(999_999)), "1.0 M");
        assert_eq!(format_compact_bytes(Some(0)), "0 B");
        assert_eq!(format_compact_bytes(Some(4096)), "4.1 kB");
        assert_eq!(format_compact_bytes(None), "Unavailable");
    }

    #[test]
    fn absent_negative_and_nonfinite_measurements_remain_unavailable() {
        assert_eq!(format_count(None), "Unavailable");
        assert_eq!(format_event_rate(None), "Unavailable");
        assert_eq!(format_event_rate(Some(f64::NAN)), "Unavailable");
        assert_eq!(format_event_rate(Some(f64::INFINITY)), "Unavailable");
        assert_eq!(format_event_rate(Some(-1.0)), "Unavailable");
        assert_eq!(format_milliseconds(Some(f64::NEG_INFINITY)), "Unavailable");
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
        assert_eq!(rows[2].2, "Waiting for event-batch statistics");
        assert_eq!(rows[3].2, "Application display policy");
        assert_eq!(rows[4].2, "Unavailable");
        assert_eq!(rows[5].2, "Unavailable");
        adjustment.observed_batches = Some(0);
        adjustment.median_events_per_us = Some(0.0);
        let rows = display_adjustment_rows(Some(&adjustment));
        assert_eq!(rows[4].2, "0");
        assert_eq!(rows[5].2, "0 Hz");
    }

    #[test]
    fn dropped_packet_availability_distinguishes_unavailable_zero_and_nonzero() {
        let mut snapshot = running_telemetry_snapshot();
        let acquisition = &mut snapshot.diagnostics.as_mut().unwrap().acquisition;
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
}
