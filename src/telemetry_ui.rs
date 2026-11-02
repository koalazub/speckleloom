use crate::{
    capture_protocol::Source,
    process_supervisor::{Phase, Snapshot},
    ui_design::{self, Palette},
};
use gpui::prelude::*;
use gpui::{
    Context, FontWeight, IntoElement, Render, Subscription, TextAlign, Window, div, px, rgb,
};
use std::time::{Duration, Instant};

pub(crate) const TELEMETRY_SAMPLE_INTERVAL: Duration = Duration::from_millis(250);
const PRIMARY_GROUP_WIDTH: f32 = 296.0;
const PRIMARY_VALUE_COLUMN_WIDTH: f32 = 132.0;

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

pub(crate) struct TelemetryPanel {
    snapshot: Snapshot,
    snapshot_update_gate: SnapshotUpdateGate,
    rendered_cadence: RenderedCadenceSampler,
    rendered_fps: Option<f64>,
    pending_rendered_fps: Option<f64>,
    show_details: bool,
    _appearance_subscription: Subscription,
}

impl TelemetryPanel {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let appearance_subscription = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
        Self {
            snapshot: Snapshot::default(),
            snapshot_update_gate: SnapshotUpdateGate::default(),
            rendered_cadence: RenderedCadenceSampler::default(),
            rendered_fps: None,
            pending_rendered_fps: None,
            show_details: false,
            _appearance_subscription: appearance_subscription,
        }
    }

    fn toggle_details(&mut self, cx: &mut Context<Self>) {
        self.show_details = !self.show_details;
        cx.notify();
    }

    pub(crate) fn update_snapshot(&mut self, snapshot: &Snapshot, cx: &mut Context<Self>) {
        let now = Instant::now();
        let prompt_transition = telemetry_state_changed(&self.snapshot, snapshot);
        if snapshot.phase != Phase::Running || snapshot.source != self.snapshot.source {
            self.rendered_cadence.reset(snapshot.source);
            self.pending_rendered_fps = None;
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
            return "Telemetry unavailable".into();
        };
        format!(
            "{} · {} · Preview {} · Recording {}",
            format_event_count(diagnostics.acquisition.total_events),
            format_event_rate(diagnostics.acquisition.total_rate_hz),
            format_fps(diagnostics.preview.fps),
            recording_status(Some(&diagnostics.recording)),
        )
    }

    pub(crate) fn observe_painted_frame(
        &mut self,
        source: Source,
        sequence: u64,
        _cx: &mut Context<Self>,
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
                || previous.preview.paused != current.preview.paused
                || previous.visualization.phase != current.visualization.phase
                || previous.visualization.error != current.visualization.error
        }
        (None, None) => false,
        _ => true,
    }
}

impl Render for TelemetryPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                "Events",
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
                "Preview",
                [
                    (
                        "worker-cadence",
                        "Worker cadence",
                        format_fps(preview.and_then(|value| value.fps)),
                    ),
                    (
                        "rendered-cadence",
                        "Rendered cadence",
                        format_fps(self.rendered_fps),
                    ),
                ],
                palette,
            ),
            metric_group(
                "recording",
                "Recording",
                [
                    (
                        "recording-status",
                        "Status",
                        recording_status(recording).to_owned(),
                    ),
                    (
                        "written-size",
                        "Written",
                        format_compact_bytes(recording.and_then(|value| value.bytes_written)),
                    ),
                ],
                palette,
            ),
        ];
        let detail_sections = [
            detail_section(
                "session",
                "Session",
                [("session-elapsed", "Elapsed", elapsed)],
                palette,
            ),
            detail_section(
                "acquisition",
                "Event totals and delivery",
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
                        "Acquisition backlog",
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
                "Recording details",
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
                        "Recorder queue",
                        with_unit(
                            format_count(recording.and_then(|value| value.queue_bytes)),
                            "bytes",
                        ),
                    ),
                    (
                        "recording-finalized",
                        "Finalized",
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
                "Recording error",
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
                "preview",
                "Preview details",
                [
                    (
                        "preview-worker-cadence",
                        "Worker cadence",
                        format_fps(preview.and_then(|value| value.fps)),
                    ),
                    (
                        "preview-rendered-cadence",
                        "Rendered cadence",
                        format_fps(self.rendered_fps),
                    ),
                    (
                        "preview-frame-sequence",
                        "Rendered frame sequence",
                        format_count(preview.and_then(|value| value.sequence)),
                    ),
                    (
                        "preview-accumulation",
                        "Accumulation interval",
                        preview.and_then(|value| value.accumulation_ms).map_or_else(
                            || "Unavailable".to_owned(),
                            |value| format!("{value} ms"),
                        ),
                    ),
                    (
                        "preview-state",
                        "Preview state",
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
                "visualization",
                "Visualization details",
                [
                    (
                        "visualization-state",
                        "Viewer state",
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
                        "Viewer queue",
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
                "Viewer error",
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
        let details_label = telemetry_details_label(self.show_details);
        let details_toggle = div()
            .id("telemetry-details-toggle")
            .debug_selector(|| "telemetry-details-toggle".to_owned())
            .tab_index(0)
            .tab_stop(true)
            .role(gpui::Role::Button)
            .aria_label(details_label)
            .aria_expanded(self.show_details)
            .aria_keyshortcuts("Enter Space")
            .focus_visible(|style| style.border_color(rgb(palette.accent)))
            .min_h(px(38.))
            .px_3()
            .py_2()
            .border_1()
            .border_color(rgb(palette.control_border))
            .rounded_md()
            .bg(rgb(palette.inset))
            .text_color(rgb(palette.text))
            .cursor_pointer()
            .child(format!(
                "{} {details_label}",
                if self.show_details { "▾" } else { "▸" }
            ))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_details(cx)))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if !event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.toggle_details(cx);
                    cx.stop_propagation();
                }
            }));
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
            .border_1()
            .border_color(rgb(palette.border))
            .rounded_lg()
            .text_color(rgb(palette.text))
            .child(
                div()
                    .text_size(px(16.))
                    .line_height(px(24.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Telemetry"),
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
            .child(div().w_full().flex().justify_end().child(details_toggle))
            .when(self.show_details, |panel| {
                panel.child(
                    div()
                        .id("telemetry-details")
                        .debug_selector(|| "telemetry-details".to_owned())
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .text_size(px(14.))
                                .line_height(px(20.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Technical details"),
                        )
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
            })
    }
}

fn available_dropped_packets(
    value: Option<&crate::capture_protocol::AcquisitionDiagnostics>,
) -> Option<u64> {
    value
        .filter(|diagnostics| diagnostics.dropped_packets_available)
        .and_then(|diagnostics| diagnostics.dropped_packets)
}

fn telemetry_details_label(expanded: bool) -> &'static str {
    if expanded {
        "Hide technical details"
    } else {
        "Show technical details"
    }
}

fn recording_status(value: Option<&crate::capture_protocol::RecordingDiagnostics>) -> &'static str {
    match value.and_then(|diagnostics| diagnostics.phase) {
        Some(crate::capture_protocol::wire::RecordingPhase::Idle) => "Idle",
        Some(crate::capture_protocol::wire::RecordingPhase::Starting) => "Starting",
        Some(crate::capture_protocol::wire::RecordingPhase::Recording) => "Active",
        Some(crate::capture_protocol::wire::RecordingPhase::Flushing) => "Finalizing",
        Some(crate::capture_protocol::wire::RecordingPhase::Completed) => "Finished",
        Some(crate::capture_protocol::wire::RecordingPhase::Failed) => "Failed",
        Some(_) | None => "Unavailable",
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
        .w(px(PRIMARY_GROUP_WIDTH))
        .min_w(px(248.))
        .flex_initial()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(18.))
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
                .text_size(px(13.))
                .line_height(px(20.))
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
        .w(px(PRIMARY_VALUE_COLUMN_WIDTH))
        .min_w(px(PRIMARY_VALUE_COLUMN_WIDTH))
        .flex_shrink_0()
        .font_family(ui_design::METRIC_FONT_FAMILY)
        .text_size(px(14.))
        .line_height(px(20.))
        .font_weight(FontWeight::MEDIUM)
        .text_align(TextAlign::Right)
        .text_color(rgb(palette.text))
        .child(value)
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
        .min_w(px(230.))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(18.))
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
                .text_size(px(12.))
                .line_height(px(18.))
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
                .text_size(px(ui_design::METRIC_FONT_SIZE))
                .line_height(px(18.))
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
                .text_size(px(12.))
                .line_height(px(18.))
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
                .text_size(px(13.))
                .max_h(px(96.))
                .overflow_y_scroll()
                .line_height(px(19.))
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
    use gpui::{AppContext, Bounds, Entity, TestAppContext, WindowAppearance, size};

    struct TelemetryHost {
        panel: Entity<TelemetryPanel>,
        focus_handle: gpui::FocusHandle,
    }

    impl TelemetryHost {
        fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
            let focus_handle = cx.focus_handle();
            focus_handle.focus(window, cx);
            Self {
                panel: cx.new(|cx| TelemetryPanel::new(window, cx)),
                focus_handle,
            }
        }
    }

    impl Render for TelemetryHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                },
                preview: PreviewDiagnostics {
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
                "Unavailable"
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
            "Unavailable"
        );
        assert_eq!(
            visualization_status(Some(&diagnostics.visualization)),
            "Unavailable"
        );
        assert_eq!(recording_status(None), "Unavailable");
        assert_eq!(visualization_status(None), "Unavailable");
        diagnostics.recording.phase = Some(wire::RecordingPhase::Recording);
        diagnostics.visualization.phase = Some(wire::VisualizationPhase::Connected);
        assert_eq!(recording_status(Some(&diagnostics.recording)), "Active");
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
        let (panel, cx) = cx.add_window_view(|window, cx| TelemetryPanel::new(window, cx));
        assert_eq!(
            panel.update(cx, |panel, _| panel.compact_summary()),
            "Telemetry unavailable"
        );

        let mut incoming = running_telemetry_snapshot();
        panel.update(cx, |panel, cx| panel.update_snapshot(&incoming, cx));
        let published = "1.0 k events · 120 kHz · Preview 30 fps · Recording Active";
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
            assert_eq!(
                panel.compact_summary(),
                "2.0 k events · 42.6 Hz · Preview 30 fps · Recording Active"
            );
        });
    }

    #[gpui::test]
    fn telemetry_publishes_pause_failure_and_final_recording_counts_immediately(
        cx: &mut TestAppContext,
    ) {
        let (panel, cx) = cx.add_window_view(|window, cx| TelemetryPanel::new(window, cx));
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
    fn snapshot_gate_coalesces_incoming_updates_with_an_explicit_bound() {
        let mut gate = SnapshotUpdateGate::default();
        assert_eq!(TELEMETRY_SAMPLE_INTERVAL, Duration::from_millis(250));
        assert!(gate.should_publish(Instant::now()));
        assert!(!gate.should_publish(Instant::now()));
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

    fn bounds_edges(bounds: &Bounds<gpui::Pixels>) -> (f32, f32, f32, f32) {
        (
            bounds.origin.x.into(),
            bounds.origin.y.into(),
            (bounds.origin.x + bounds.size.width).into(),
            (bounds.origin.y + bounds.size.height).into(),
        )
    }

    fn assert_inside(outer: &Bounds<gpui::Pixels>, inner: &Bounds<gpui::Pixels>, name: &str) {
        let (left, top, right, bottom) = bounds_edges(inner);
        let (outer_left, outer_top, outer_right, outer_bottom) = bounds_edges(outer);
        assert!(left >= outer_left - 1.0, "{name} escaped the leading edge");
        assert!(top >= outer_top - 1.0, "{name} escaped the top edge");
        assert!(right <= outer_right + 1.0, "{name} overflowed horizontally");
        assert!(bottom <= outer_bottom + 1.0, "{name} overflowed vertically");
        assert!(inner.size.width > px(0.0), "{name} has no laid-out width");
        assert!(inner.size.height > px(0.0), "{name} has no laid-out height");
    }

    fn bounds_overlap(left: &Bounds<gpui::Pixels>, right: &Bounds<gpui::Pixels>) -> bool {
        let (left_x, left_y, left_right, left_bottom) = bounds_edges(left);
        let (right_x, right_y, right_right, right_bottom) = bounds_edges(right);
        left_x < right_right
            && right_x < left_right
            && left_y < right_bottom
            && right_y < left_bottom
    }

    fn assert_disjoint(bounds: &[Bounds<gpui::Pixels>], name: &str) {
        for index in 0..bounds.len() {
            for other in &bounds[index + 1..] {
                assert!(
                    !bounds_overlap(&bounds[index], other),
                    "{name} overlap: {:?} and {:?}",
                    bounds[index],
                    other
                );
            }
        }
    }

    #[gpui::test]
    fn mounted_technical_details_support_keyboard_and_pointer_activation(cx: &mut TestAppContext) {
        let (host, window_cx) = cx.add_window_view(TelemetryHost::new);
        let panel = host.update(window_cx, |host, _| host.panel.clone());
        window_cx.update(|window, app| window.draw(app).clear(app));
        let toggle_bounds = window_cx.debug_bounds("telemetry-details-toggle").unwrap();
        assert!(toggle_bounds.size.width >= px(24.0));
        assert!(toggle_bounds.size.height >= px(24.0));
        assert!(!panel.update(window_cx, |panel, _| panel.show_details));
        assert_eq!(telemetry_details_label(false), "Show technical details");
        assert!(window_cx.debug_bounds("telemetry-details").is_none());

        window_cx.simulate_keystrokes("tab enter");
        assert!(panel.update(window_cx, |panel, _| panel.show_details));
        assert_eq!(telemetry_details_label(true), "Hide technical details");
        assert!(window_cx.debug_bounds("telemetry-details").is_some());

        window_cx.simulate_keystrokes("space");
        assert!(!panel.update(window_cx, |panel, _| panel.show_details));
        let toggle_bounds = window_cx.debug_bounds("telemetry-details-toggle").unwrap();
        window_cx.simulate_click(toggle_bounds.center(), gpui::Modifiers::default());
        assert!(panel.update(window_cx, |panel, _| panel.show_details));
        assert!(window_cx.debug_bounds("telemetry-details").is_some());
    }

    #[gpui::test]
    fn mounted_groups_and_value_slots_fit_narrow_laptop_and_wide_layouts(cx: &mut TestAppContext) {
        let (host, window_cx) = cx.add_window_view(TelemetryHost::new);
        let panel = host.update(window_cx, |host, _| host.panel.clone());
        let mut incoming = running_telemetry_snapshot();
        panel.update(window_cx, |panel, cx| {
            panel.update_snapshot(&incoming, cx);
            panel.show_details = true;
            cx.notify();
        });
        let mut narrow_primary_size = None;
        let mut narrow_label_size = None;
        let mut narrow_exact_value_size = None;

        for (width, height) in [
            (420.0, 640.0),
            (640.0, 480.0),
            (1100.0, 800.0),
            (1600.0, 1000.0),
        ] {
            window_cx.update(|window, app| {
                window.resize(size(px(width), px(height)));
                window.draw(app).clear(app);
            });
            let panel_bounds = window_cx.debug_bounds("telemetry-panel").unwrap();
            let primary_ids = [
                "telemetry-group-events",
                "telemetry-group-preview",
                "telemetry-group-recording",
            ];
            let primary_bounds = primary_ids
                .into_iter()
                .map(|id| {
                    let bounds = window_cx.debug_bounds(id).unwrap();
                    assert_inside(&panel_bounds, &bounds, id);
                    bounds
                })
                .collect::<Vec<_>>();
            assert_disjoint(&primary_bounds, "primary telemetry groups");
            for (label_id, value_id) in [
                (
                    "telemetry-label-total-events",
                    "telemetry-value-total-events",
                ),
                ("telemetry-label-event-rate", "telemetry-value-event-rate"),
                (
                    "telemetry-label-worker-cadence",
                    "telemetry-value-worker-cadence",
                ),
                (
                    "telemetry-label-rendered-cadence",
                    "telemetry-value-rendered-cadence",
                ),
                (
                    "telemetry-label-recording-status",
                    "telemetry-value-recording-status",
                ),
                (
                    "telemetry-label-written-size",
                    "telemetry-value-written-size",
                ),
            ] {
                let label = window_cx.debug_bounds(label_id).unwrap();
                let value = window_cx.debug_bounds(value_id).unwrap();
                assert!(
                    bounds_edges(&label).2 <= bounds_edges(&value).0 + 1.0,
                    "{label_id} overlaps {value_id}: label={label:?}, value={value:?}"
                );
                assert_eq!(value.size.width, px(PRIMARY_VALUE_COLUMN_WIDTH));
            }

            let detail_ids = [
                "telemetry-detail-section-session",
                "telemetry-detail-section-acquisition",
                "telemetry-detail-section-recording",
                "telemetry-detail-section-preview",
                "telemetry-detail-section-visualization",
            ];
            let detail_bounds = detail_ids
                .into_iter()
                .map(|id| {
                    let bounds = window_cx.debug_bounds(id).unwrap();
                    assert_inside(&panel_bounds, &bounds, id);
                    bounds
                })
                .collect::<Vec<_>>();
            assert_disjoint(&detail_bounds, "technical detail groups");
            assert_inside(
                &panel_bounds,
                &window_cx
                    .debug_bounds("telemetry-detail-value-acquisition-dropped-packets")
                    .unwrap(),
                "unavailable dropped-packet value",
            );

            if width == 640.0 {
                narrow_primary_size = Some(
                    window_cx
                        .debug_bounds("telemetry-value-total-events")
                        .unwrap()
                        .size,
                );
                narrow_label_size = Some(
                    window_cx
                        .debug_bounds("telemetry-label-total-events")
                        .unwrap()
                        .size,
                );
                narrow_exact_value_size = Some(
                    window_cx
                        .debug_bounds("telemetry-detail-value-acquisition-total-events")
                        .unwrap()
                        .size,
                );
            }
        }

        incoming.phase = Phase::Completed;
        let acquisition = &mut incoming.diagnostics.as_mut().unwrap().acquisition;
        acquisition.total_events = Some(u64::MAX);
        acquisition.positive_events = Some(u64::MAX);
        panel.update(window_cx, |panel, cx| panel.update_snapshot(&incoming, cx));
        window_cx.update(|window, app| {
            window.resize(size(px(640.0), px(480.0)));
            window.draw(app).clear(app);
        });
        assert_eq!(
            window_cx
                .debug_bounds("telemetry-value-total-events")
                .unwrap()
                .size,
            narrow_primary_size.unwrap()
        );
        assert_eq!(
            window_cx
                .debug_bounds("telemetry-label-total-events")
                .unwrap()
                .size,
            narrow_label_size.unwrap()
        );
        assert_eq!(
            window_cx
                .debug_bounds("telemetry-detail-value-acquisition-total-events")
                .unwrap()
                .size,
            narrow_exact_value_size.unwrap()
        );

        incoming.diagnostics = None;
        panel.update(window_cx, |panel, cx| panel.update_snapshot(&incoming, cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        let panel_bounds = window_cx.debug_bounds("telemetry-panel").unwrap();
        for id in [
            "telemetry-group-events",
            "telemetry-group-preview",
            "telemetry-group-recording",
            "telemetry-detail-section-acquisition",
            "telemetry-detail-section-recording",
            "telemetry-detail-section-preview",
            "telemetry-detail-section-visualization",
        ] {
            assert_inside(&panel_bounds, &window_cx.debug_bounds(id).unwrap(), id);
        }
        assert_eq!(format_event_count(None), "Unavailable");
        assert_eq!(format_event_rate(None), "Unavailable");
        assert_eq!(recording_status(None), "Unavailable");
    }

    fn luminance(color: u32) -> f64 {
        let channel = |shift: u32| {
            let value = ((color >> shift) & 255u32) as f64 / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    fn contrast(foreground: u32, background: u32) -> f64 {
        let foreground = luminance(foreground);
        let background = luminance(background);
        (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05)
    }

    #[test]
    fn telemetry_text_control_and_focus_pairs_meet_theme_contrast_thresholds() {
        for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
            let palette = Palette::for_appearance(appearance);
            assert!(contrast(palette.secondary, palette.surface) >= 4.5);
            assert!(contrast(palette.text, palette.surface) >= 4.5);
            assert!(contrast(palette.text, palette.inset) >= 4.5);
            assert!(contrast(palette.control_border, palette.surface) >= 3.0);
            assert!(contrast(palette.control_border, palette.inset) >= 3.0);
            assert!(contrast(palette.accent, palette.surface) >= 3.0);
            assert!(contrast(palette.accent, palette.inset) >= 3.0);
        }
    }
}
