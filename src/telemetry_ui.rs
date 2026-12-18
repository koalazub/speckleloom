#[path = "telemetry_model.rs"]
mod telemetry_model;

pub(crate) use telemetry_model::*;

use crate::capture_protocol::Source;
use crate::process_supervisor::{Phase, Snapshot};
use crate::ui_design::{
    self, CAPTION_LINE_HEIGHT_REM, CAPTION_TEXT_REM, Palette,
    TELEMETRY_DETAIL_SECTION_MIN_WIDTH_REM, TELEMETRY_DETAIL_TEXT_MAX_HEIGHT_REM,
    TELEMETRY_GROUP_MIN_WIDTH_REM,
};
use gpui::prelude::*;
use gpui::{
    Context, Div, FontWeight, IntoElement, Render, SharedString, Subscription, TextAlign, Window,
    div, rems, rgb,
};
use std::time::Instant;

pub(crate) struct TelemetryPanel {
    publication: OwnedPublicationKey,
    source: Option<Source>,
    phase: Phase,
    view: TelemetryView,
    #[cfg(test)]
    compact_summary_text: String,
    compact_summary_parts: Vec<SharedString>,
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
        let initial = Snapshot::default();
        let summary = compact_summary(&initial, None);
        Self {
            publication: OwnedPublicationKey::default(),
            source: None,
            phase: Phase::Idle,
            view: TelemetryView::derive(&initial, None),
            compact_summary_parts: compact_summary_parts(&summary),
            #[cfg(test)]
            compact_summary_text: summary,
            snapshot_update_gate: SnapshotUpdateGate::default(),
            rendered_cadence: RenderedCadenceSampler::default(),
            rendered_fps: None,
            pending_rendered_fps: None,
            loop_pass: LoopPassTracker::default(),
            _appearance_subscription: appearance_subscription,
        }
    }

    pub(crate) fn update_snapshot(&mut self, snapshot: &Snapshot, cx: &mut Context<'_, Self>) {
        self.update_snapshot_at(snapshot, Instant::now(), cx);
    }

    pub(crate) fn update_snapshot_at(
        &mut self,
        snapshot: &Snapshot,
        now: Instant,
        cx: &mut Context<'_, Self>,
    ) {
        let prompt_transition = !self.publication.matches_snapshot(snapshot);
        if snapshot.phase != Phase::Running || snapshot.source != self.source {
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
            if prompt_transition {
                self.snapshot_update_gate.last_published_at = Some(now);
            }
            self.publication = OwnedPublicationKey::from_snapshot(snapshot);
            self.phase = snapshot.phase.clone();
            self.source = snapshot.source;
            self.rendered_fps = self.pending_rendered_fps;
            let summary = compact_summary(snapshot, self.loop_pass.summary().as_deref());
            self.compact_summary_parts = compact_summary_parts(&summary);
            #[cfg(test)]
            {
                self.compact_summary_text = summary;
            }
            self.view = TelemetryView::derive(snapshot, self.rendered_fps);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn compact_summary(&self) -> String {
        self.compact_summary_text.clone()
    }

    pub(crate) fn compact_summary_parts(&self) -> &[SharedString] {
        &self.compact_summary_parts
    }

    pub(crate) fn observe_painted_frame(
        &mut self,
        source: Source,
        sequence: u64,
        _cx: &mut Context<'_, Self>,
    ) {
        self.observe_painted_frame_at(source, sequence, Instant::now());
    }

    pub(crate) fn observe_painted_frame_at(
        &mut self,
        source: Source,
        sequence: u64,
        now: Instant,
    ) {
        if self.phase != Phase::Running || self.source != Some(source) {
            return;
        }
        if let Some(rate) = self.rendered_cadence.observe(source, sequence, now) {
            self.pending_rendered_fps = Some(rate);
        }
    }
}

impl Render for TelemetryPanel {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = Palette::for_appearance(window.appearance());
        let view = &self.view;
        div()
            .id("telemetry-panel")
            .debug_selector(|| "telemetry-panel".to_owned())
            .w_full()
            .min_w_0()
            .flex()
            .flex_none()
            .flex_col()
            .gap_3()
            .text_color(rgb(palette.text))
            .child(
                div()
                    .id("telemetry-panel-title")
                    .debug_selector(|| "telemetry-panel-title".to_owned())
                    .role(gpui::Role::Heading)
                    .aria_level(2)
                    .aria_label(MEASUREMENTS_TITLE)
                    .child(crate::design_controls::card_title(MEASUREMENTS_TITLE)),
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
                    .children(
                        view.primary_groups
                            .iter()
                            .map(|group| metric_group(group, palette)),
                    ),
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
                            .children(
                                view.detail_sections
                                    .iter()
                                    .map(|section| detail_section(section, palette)),
                            ),
                    ),
            )
    }
}

fn telemetry_heading(title: &'static str) -> Div {
    div()
        .text_size(rems(CAPTION_TEXT_REM))
        .line_height(rems(CAPTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title)
}

fn metric_group(group: &TelemetryGroup, palette: Palette) -> gpui::Stateful<gpui::Div> {
    let id = group.id;
    div()
        .id(gpui::ElementId::Name(
            format!("telemetry-group-{id}").into(),
        ))
        .debug_selector(|| format!("telemetry-group-{id}"))
        .role(gpui::Role::Group)
        .aria_label(group.title)
        .w(rems(PRIMARY_GROUP_WIDTH_REM))
        .min_w(rems(TELEMETRY_GROUP_MIN_WIDTH_REM))
        .flex_initial()
        .flex()
        .flex_col()
        .gap_2()
        .child(telemetry_heading(group.title))
        .children(group.metrics.iter().map(|row| metric_cell(row, palette)))
}

fn metric_cell(row: &TelemetryRow, palette: Palette) -> gpui::Stateful<gpui::Div> {
    let id = row.id;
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
                .text_size(rems(CAPTION_TEXT_REM))
                .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(palette.secondary))
                .child(row.label),
        )
        .child(metric_value(id, row.value.clone(), palette))
}

fn metric_value(
    id: &'static str,
    value: SharedString,
    palette: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(gpui::ElementId::Name(
            format!("telemetry-value-{id}").into(),
        ))
        .debug_selector(|| format!("telemetry-value-{id}"))
        .w(rems(PRIMARY_VALUE_COLUMN_WIDTH_REM))
        .min_w(rems(PRIMARY_VALUE_COLUMN_WIDTH_REM))
        .flex_shrink_0()
        .font_family(ui_design::METRIC_FONT_FAMILY)
        .text_size(rems(ui_design::BODY_TEXT_REM))
        .line_height(rems(ui_design::BODY_LINE_HEIGHT_REM))
        .font_weight(FontWeight::MEDIUM)
        .text_align(TextAlign::Right)
        .text_color(rgb(palette.text))
        .child(value)
}

fn detail_section(section: &TelemetrySection, palette: Palette) -> gpui::Stateful<gpui::Div> {
    let id = section.id;
    div()
        .id(gpui::ElementId::Name(
            format!("telemetry-detail-section-{id}").into(),
        ))
        .debug_selector(|| format!("telemetry-detail-section-{id}"))
        .role(gpui::Role::Group)
        .aria_label(section.title)
        .flex_1()
        .min_w(rems(TELEMETRY_DETAIL_SECTION_MIN_WIDTH_REM))
        .flex()
        .flex_col()
        .gap_2()
        .child(telemetry_heading(section.title))
        .children(section.rows.iter().map(|row| detail_row(row, palette)))
}

fn detail_row(row: &TelemetryRow, palette: Palette) -> gpui::Stateful<gpui::Div> {
    let id = row.id;
    let value = div()
        .id(gpui::ElementId::Name(
            format!("telemetry-detail-value-{id}").into(),
        ))
        .debug_selector(|| format!("telemetry-detail-value-{id}"))
        .w_full()
        .min_w_0();
    let value = match row.kind {
        TelemetryRowKind::Metric => value
            .font_family(ui_design::METRIC_FONT_FAMILY)
            .text_size(rems(CAPTION_TEXT_REM))
            .line_height(rems(CAPTION_LINE_HEIGHT_REM))
            .text_align(TextAlign::Right)
            .text_color(rgb(palette.text))
            .child(row.value.clone()),
        TelemetryRowKind::Text => crate::design_controls::nested_y_scroll(
            value
                .text_size(rems(CAPTION_TEXT_REM))
                .max_h(rems(TELEMETRY_DETAIL_TEXT_MAX_HEIGHT_REM))
                .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(palette.text))
                .child(row.value.clone()),
        ),
    };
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
                .text_size(rems(CAPTION_TEXT_REM))
                .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(palette.secondary))
                .child(row.label),
        )
        .child(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture_protocol::{
        AcquisitionDiagnostics, Diagnostics, PreviewDiagnostics, ProtocolError,
        RecordingDiagnostics, RepresentativeEventWindowBucketDiagnostics,
        RepresentativeEventWindowDiagnostics, VisualizationDiagnostics, decode_diagnostics, wire,
    };
    use gpui::{AppContext, Entity, TestAppContext};
    use std::time::Duration;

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
                    representative_window: None,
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
                    error_category: None,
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
    fn unknown_wire_statuses_are_rejected_at_decode_and_known_labels_are_exhaustive(
        _cx: &mut TestAppContext,
    ) {
        for raw in 6..=u8::MAX {
            let mut builder = flatbuffers::FlatBufferBuilder::new();
            let recording = wire::raw::RecordingDiagnostics::create(
                &mut builder,
                &wire::raw::RecordingDiagnosticsArgs {
                    phase: wire::raw::RecordingPhase(raw),
                    ..Default::default()
                },
            );
            let diagnostics = wire::raw::Diagnostics::create(
                &mut builder,
                &wire::raw::DiagnosticsArgs {
                    recording: Some(recording),
                    ..Default::default()
                },
            );
            builder.finish(diagnostics, None);
            let diagnostics = flatbuffers::root::<wire::Diagnostics<'_>>(builder.finished_data())
                .expect("synthetic diagnostics flatbuffer");
            let decoded = decode_diagnostics(diagnostics);
            assert!(
                matches!(
                    &decoded,
                    Err(ProtocolError::UnknownEnum(error))
                        if error.enum_name == "RecordingPhase" && error.raw == u16::from(raw)
                ),
                "raw recording phase {raw}: {decoded:?}"
            );
        }
        for raw in 4..=u8::MAX {
            let mut builder = flatbuffers::FlatBufferBuilder::new();
            let visualization = wire::raw::VisualizationDiagnostics::create(
                &mut builder,
                &wire::raw::VisualizationDiagnosticsArgs {
                    phase: wire::raw::VisualizationPhase(raw),
                    ..Default::default()
                },
            );
            let diagnostics = wire::raw::Diagnostics::create(
                &mut builder,
                &wire::raw::DiagnosticsArgs {
                    visualization: Some(visualization),
                    ..Default::default()
                },
            );
            builder.finish(diagnostics, None);
            let diagnostics = flatbuffers::root::<wire::Diagnostics<'_>>(builder.finished_data())
                .expect("synthetic diagnostics flatbuffer");
            let decoded = decode_diagnostics(diagnostics);
            assert!(
                matches!(
                    &decoded,
                    Err(ProtocolError::UnknownEnum(error))
                        if error.enum_name == "VisualizationPhase" && error.raw == u16::from(raw)
                ),
                "raw visualization phase {raw}: {decoded:?}"
            );
        }
        let mut snapshot = running_telemetry_snapshot();
        let diagnostics = snapshot
            .diagnostics
            .as_mut()
            .expect("telemetry diagnostics fixture");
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
                    panel
                        .snapshot_update_gate
                        .last_published_at
                        .expect("published snapshot timestamp"),
                    panel.publication.clone(),
                    panel.rendered_fps,
                )
            });
            incoming.elapsed += Duration::from_millis(1);
            let diagnostics = incoming
                .diagnostics
                .as_mut()
                .expect("telemetry diagnostics fixture");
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
                let published_at = panel
                    .snapshot_update_gate
                    .last_published_at
                    .expect("published snapshot timestamp");
                if published_at == before.0 {
                    suppressed_redraws += 1;
                    assert_eq!(panel.publication, before.1);
                    assert_eq!(panel.rendered_fps, before.2);
                } else {
                    assert!(published_at.duration_since(before.0) >= TELEMETRY_SAMPLE_INTERVAL);
                    assert!(panel.publication.matches_snapshot(&incoming));
                    assert_eq!(
                        panel.view,
                        TelemetryView::derive(&incoming, panel.rendered_fps)
                    );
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

        let acquisition = &mut incoming
            .diagnostics
            .as_mut()
            .expect("telemetry diagnostics fixture")
            .acquisition;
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
    fn compact_summary_foregrounds_the_representative_window_when_present(cx: &mut TestAppContext) {
        let (panel, cx) = cx.add_window_view(TelemetryPanel::new);
        let mut incoming = running_telemetry_snapshot();
        incoming
            .diagnostics
            .as_mut()
            .expect("telemetry diagnostics fixture")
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
                total_events: 20,
                positive_events: 14,
                negative_events: 6,
            }],
        });
        panel.update(cx, |panel, cx| panel.update_snapshot(&incoming, cx));
        assert_eq!(
            panel.update(cx, |panel, _| panel.compact_summary()),
            "window 42 events · 105 kHz"
        );
    }

    #[gpui::test]
    fn telemetry_publishes_pause_failure_and_final_recording_counts_immediately(
        cx: &mut TestAppContext,
    ) {
        let (panel, cx) = cx.add_window_view(TelemetryPanel::new);
        let mut incoming = running_telemetry_snapshot();
        panel.update(cx, |panel, cx| panel.update_snapshot(&incoming, cx));
        incoming
            .diagnostics
            .as_mut()
            .expect("telemetry diagnostics fixture")
            .preview
            .paused = true;
        panel.update(cx, |panel, cx| {
            panel.update_snapshot(&incoming, cx);
            assert!(panel.publication.matches_snapshot(&incoming));
            assert_eq!(
                panel
                    .view
                    .detail_sections
                    .iter()
                    .find(|section| section.id == "preview")
                    .and_then(|section| section.rows.iter().find(|row| row.id == "preview-state"))
                    .map(|row| row.value.as_ref()),
                Some("Paused")
            );
        });
        let recording = &mut incoming
            .diagnostics
            .as_mut()
            .expect("telemetry diagnostics fixture")
            .recording;
        recording.phase = Some(wire::RecordingPhase::Failed);
        recording.error = Some("Synthetic recording failure".into());
        recording.bytes_written = Some(8192);
        panel.update(cx, |panel, cx| {
            panel.update_snapshot(&incoming, cx);
            assert!(panel.publication.matches_snapshot(&incoming));
            assert_eq!(
                panel
                    .view
                    .detail_sections
                    .iter()
                    .find(|section| section.id == "recording")
                    .and_then(|section| section.rows.iter().find(|row| row.id == "recording-error"))
                    .map(|row| row.value.as_ref()),
                Some("Synthetic recording failure")
            );
        });
        let recording = &mut incoming
            .diagnostics
            .as_mut()
            .expect("telemetry diagnostics fixture")
            .recording;
        recording.phase = Some(wire::RecordingPhase::Completed);
        recording.error = None;
        recording.bytes_written = Some(16_384);
        recording.events_written = Some(4096);
        recording.finalized = true;
        panel.update(cx, |panel, cx| {
            panel.update_snapshot(&incoming, cx);
            assert!(panel.publication.matches_snapshot(&incoming));
            assert_eq!(
                panel
                    .view
                    .detail_sections
                    .iter()
                    .find(|section| section.id == "recording")
                    .and_then(|section| section
                        .rows
                        .iter()
                        .find(|row| row.id == "recording-finalized"))
                    .map(|row| row.value.as_ref()),
                Some("Yes")
            );
        });
        incoming.phase = Phase::Completed;
        incoming.elapsed = Duration::from_secs(10);
        panel.update(cx, |panel, cx| {
            panel.update_snapshot(&incoming, cx);
            assert_eq!(panel.phase, Phase::Completed);
            assert_eq!(
                panel
                    .view
                    .detail_sections
                    .iter()
                    .find(|section| section.id == "session")
                    .and_then(|section| section.rows.iter().find(|row| row.id == "session-elapsed"))
                    .map(|row| row.value.as_ref()),
                Some("10 s")
            );
        });
        cx.update(|window, app| window.draw(app).clear(app));
    }

    #[gpui::test]
    fn repeated_renders_paint_the_published_view_without_recloning_or_rederiving(
        cx: &mut TestAppContext,
    ) {
        let (host, cx) = cx.add_window_view(TelemetryHost::new);
        let panel = host.update(cx, |host, _| host.panel.clone());
        let mut incoming = running_telemetry_snapshot();
        let clones_before_update = crate::process_supervisor::snapshot_clone_count_for_test();
        panel.update(cx, |panel, cx| panel.update_snapshot(&incoming, cx));
        assert_eq!(
            crate::process_supervisor::snapshot_clone_count_for_test(),
            clones_before_update
        );
        let derives_after_publish = telemetry_view_derive_count_for_test();
        let clones_before = crate::process_supervisor::snapshot_clone_count_for_test();
        for _ in 0..8 {
            host.update(cx, |_, cx| cx.notify());
            cx.update(|window, app| window.draw(app).clear(app));
        }
        let clones_after = crate::process_supervisor::snapshot_clone_count_for_test();
        assert_eq!(clones_after, clones_before);
        assert_eq!(
            telemetry_view_derive_count_for_test(),
            derives_after_publish
        );
        incoming
            .diagnostics
            .as_mut()
            .expect("telemetry diagnostics fixture")
            .preview
            .paused = true;
        panel.update(cx, |panel, cx| panel.update_snapshot(&incoming, cx));
        assert_eq!(
            crate::process_supervisor::snapshot_clone_count_for_test(),
            clones_after
        );
        assert_eq!(
            telemetry_view_derive_count_for_test(),
            derives_after_publish + 1
        );
    }
}
