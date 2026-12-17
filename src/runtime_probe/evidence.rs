use crate::capture_protocol::Diagnostics;
use std::{
    fmt::Display,
    hash::{Hash, Hasher},
};

const UNKNOWN_EVIDENCE_VALUE: &str = "unknown";

pub(super) struct PaintedFrameEvidence {
    pub(super) sequence: u64,
    pub(super) sensor_clock_us: u64,
    pub(super) positive_count: u64,
    pub(super) negative_count: u64,
}

fn painted_frame_digest(frame: &PaintedFrameEvidence) -> u64 {
    let mut digest = std::hash::DefaultHasher::new();
    for value in [
        frame.sequence,
        frame.sensor_clock_us,
        frame.positive_count,
        frame.negative_count,
    ] {
        value.hash(&mut digest);
    }
    digest.finish()
}

pub(super) struct ReplayTimelineEvidence {
    pub(super) cursor_us: u64,
    pub(super) start_us: u64,
    pub(super) end_us_inclusive: u64,
    pub(super) playing: bool,
    pub(super) in_point_us: Option<u64>,
    pub(super) out_point_us_exclusive: Option<u128>,
}

pub(super) struct ProbeEvidence<'a> {
    pub(super) request_id: u64,
    pub(super) pid: u32,
    pub(super) phase: String,
    pub(super) source_label: String,
    pub(super) total_events: u64,
    pub(super) output_bytes: u64,
    pub(super) frame_sequence: Option<u64>,
    pub(super) paint_sequence: u64,
    pub(super) positive_count: u64,
    pub(super) negative_count: u64,
    pub(super) preview_paused: bool,
    pub(super) settings_open: bool,
    pub(super) accumulation_ms: u32,
    pub(super) fit_to_window: bool,
    pub(super) output_directory: String,
    pub(super) recording_output_path: String,
    pub(super) error: String,
    pub(super) selected_source_label: String,
    pub(super) phase_label: String,
    pub(super) primary_label: String,
    pub(super) viewport_width: f32,
    pub(super) viewport_height: f32,
    pub(super) replay_analysis_generation: Option<u64>,
    pub(super) window_x: f32,
    pub(super) window_y: f32,
    pub(super) window_height: f32,
    pub(super) painted_frame: Option<PaintedFrameEvidence>,
    pub(super) replay_track_bounds: Option<[f32; 4]>,
    pub(super) replay_scrub_target_us: Option<u64>,
    pub(super) replay_request_pending: bool,
    pub(super) replay_timeline: Option<ReplayTimelineEvidence>,
    pub(super) replay_seek_to_paint_ms: Option<f64>,
    pub(super) diagnostics: Option<&'a Diagnostics>,
}

impl ProbeEvidence<'_> {
    pub(super) fn render(&self) -> String {
        let mut evidence = format!(
            "id={}\npid={}\nphase={}\nsource={}\ntotal={}\nbytes={}\nframe={}\npaint_sequence={}\npositive={}\nnegative={}\npaused={}\nsettings_open={}\naccumulation={}\nfit={}\noutput={}\nrecording={}\nerror={}\nselected_source={}\nphase_label={}\nprimary_label={}\nviewport_width={}\nviewport_height={}\n",
            self.request_id,
            self.pid,
            self.phase,
            self.source_label,
            self.total_events,
            self.output_bytes,
            evidence_value(self.frame_sequence),
            paint_evidence_value(self.paint_sequence, self.paint_sequence),
            paint_evidence_value(self.paint_sequence, self.positive_count),
            paint_evidence_value(self.paint_sequence, self.negative_count),
            self.preview_paused,
            self.settings_open,
            self.accumulation_ms,
            self.fit_to_window,
            self.output_directory,
            self.recording_output_path,
            self.error.replace(['\n', '\r'], " "),
            self.selected_source_label,
            self.phase_label,
            self.primary_label,
            self.viewport_width,
            self.viewport_height,
        );
        evidence.push_str(&format!(
            "replay_analysis_ready={}\nreplay_analysis_generation={}\n",
            self.replay_analysis_generation.is_some(),
            evidence_value(self.replay_analysis_generation),
        ));
        evidence.push_str(&format!(
            "window_x={}\nwindow_y={}\nwindow_height={}\n",
            self.window_x, self.window_y, self.window_height,
        ));
        if let Some(frame) = &self.painted_frame {
            evidence.push_str(&format!(
                "painted_frame_digest={}\npainted_sensor_clock_us={}\n",
                painted_frame_digest(frame),
                frame.sensor_clock_us,
            ));
        }
        if let Some([left, top, width, height]) = self.replay_track_bounds {
            evidence.push_str(&format!(
                "replay_track_left={left}\nreplay_track_top={top}\nreplay_track_width={width}\nreplay_track_height={height}\n",
            ));
        }
        evidence.push_str(&format!(
            "replay_scrubbing={}\nreplay_scrub_target={}\nreplay_request_pending={}\n",
            self.replay_scrub_target_us.is_some(),
            evidence_value(self.replay_scrub_target_us),
            self.replay_request_pending,
        ));
        if let Some(timeline) = &self.replay_timeline {
            evidence.push_str(&format!(
                "replay_cursor={}\nreplay_start={}\nreplay_end={}\nreplay_playing={}\nreplay_in={}\nreplay_out={}\n",
                timeline.cursor_us,
                timeline.start_us,
                timeline.end_us_inclusive,
                timeline.playing,
                evidence_value(timeline.in_point_us),
                evidence_value(timeline.out_point_us_exclusive),
            ));
        }
        if let Some(latency_ms) = self.replay_seek_to_paint_ms {
            evidence.push_str(&format!("replay_seek_to_paint_ms={latency_ms}\n"));
        }
        evidence.push_str(&diagnostics_evidence(self.diagnostics));
        evidence
    }
}

fn evidence_value<T: Display>(value: Option<T>) -> String {
    value.map_or_else(
        || UNKNOWN_EVIDENCE_VALUE.to_owned(),
        |value| value.to_string(),
    )
}

fn paint_evidence_value(paint_sequence: u64, value: u64) -> String {
    evidence_value((paint_sequence != 0).then_some(value))
}

fn diagnostics_evidence(diagnostics: Option<&Diagnostics>) -> String {
    match diagnostics {
        Some(diagnostics) => format!(
            "recording_phase={:?}\nrecording_finalized={}\nrecorded_events={}\nrecorded_triggers={}\npreview_fps={}\ndriver_to_worker_ms={}\n",
            diagnostics.recording.phase,
            diagnostics.recording.finalized,
            evidence_value(diagnostics.recording.events_written),
            evidence_value(diagnostics.recording.triggers_written),
            evidence_value(diagnostics.preview.fps),
            evidence_value(diagnostics.acquisition.delivery_latency_ms),
        ),
        None => format!(
            "recording_phase={}\nrecording_finalized={}\nrecorded_events={}\nrecorded_triggers={}\npreview_fps={}\ndriver_to_worker_ms={}\n",
            UNKNOWN_EVIDENCE_VALUE,
            UNKNOWN_EVIDENCE_VALUE,
            UNKNOWN_EVIDENCE_VALUE,
            UNKNOWN_EVIDENCE_VALUE,
            UNKNOWN_EVIDENCE_VALUE,
            UNKNOWN_EVIDENCE_VALUE,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_measurements_stay_unknown_and_reported_zeroes_stay_zero() {
        assert_eq!(evidence_value(None::<u64>), UNKNOWN_EVIDENCE_VALUE);
        assert_eq!(evidence_value(None::<f64>), UNKNOWN_EVIDENCE_VALUE);
        assert_eq!(evidence_value(Some(0_u64)), "0");
        assert_eq!(evidence_value(Some(60.0_f64)), "60");
        assert_eq!(paint_evidence_value(0, 0), UNKNOWN_EVIDENCE_VALUE);
        assert_eq!(paint_evidence_value(0, 7), UNKNOWN_EVIDENCE_VALUE);
        assert_eq!(paint_evidence_value(7, 0), "0");
        assert_eq!(paint_evidence_value(7, 7), "7");
    }

    #[test]
    fn absent_diagnostics_emit_unknown_recording_evidence() {
        assert_eq!(
            diagnostics_evidence(None),
            "recording_phase=unknown\nrecording_finalized=unknown\nrecorded_events=unknown\nrecorded_triggers=unknown\npreview_fps=unknown\ndriver_to_worker_ms=unknown\n"
        );
    }

    #[test]
    fn present_diagnostics_emit_reported_values_and_unknown_missing_measurements() {
        let diagnostics = Diagnostics {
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
                delivery_latency_ms: Some(1.5),
                driver_status_available: false,
                representative_window: None,
            },
            recording: crate::capture_protocol::RecordingDiagnostics {
                phase: Some(crate::capture_protocol::wire::RecordingPhase::Recording),
                path: None,
                bytes_written: None,
                events_written: None,
                triggers_written: Some(0),
                queue_bytes: None,
                finalized: false,
                error: None,
                error_category: None,
                outcome: crate::capture_protocol::wire::RecordingOutcome::Unknown,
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
            piezo: Default::default(),
            session_generation: 0,
            diagnostic_sequence: 0,
        };
        assert_eq!(
            diagnostics_evidence(Some(&diagnostics)),
            "recording_phase=Some(Recording)\nrecording_finalized=false\nrecorded_events=unknown\nrecorded_triggers=0\npreview_fps=unknown\ndriver_to_worker_ms=1.5\n"
        );
    }

    #[test]
    fn probe_evidence_render_preserves_unknowns_and_optional_sections() {
        let evidence = ProbeEvidence {
            request_id: 12,
            pid: 34,
            phase: "Running".to_string(),
            source_label: "Synthetic demo".to_string(),
            total_events: 10,
            output_bytes: 0,
            frame_sequence: None,
            paint_sequence: 0,
            positive_count: 4,
            negative_count: 6,
            preview_paused: false,
            settings_open: true,
            accumulation_ms: 50,
            fit_to_window: true,
            output_directory: "/tmp/out".to_string(),
            recording_output_path: "/tmp/out/trial.mcap".to_string(),
            error: "line one\nline two".to_string(),
            selected_source_label: "Synthetic demo".to_string(),
            phase_label: "Running".to_string(),
            primary_label: "Start Recording".to_string(),
            viewport_width: 800.0,
            viewport_height: 600.0,
            replay_analysis_generation: Some(9),
            window_x: 10.0,
            window_y: 20.0,
            window_height: 620.0,
            painted_frame: Some(PaintedFrameEvidence {
                sequence: 5,
                sensor_clock_us: 100,
                positive_count: 2,
                negative_count: 3,
            }),
            replay_track_bounds: Some([1.0, 2.0, 300.0, 40.0]),
            replay_scrub_target_us: Some(500),
            replay_request_pending: false,
            replay_timeline: Some(ReplayTimelineEvidence {
                cursor_us: 500,
                start_us: 0,
                end_us_inclusive: 1_000,
                playing: false,
                in_point_us: Some(100),
                out_point_us_exclusive: None,
            }),
            replay_seek_to_paint_ms: Some(2.5),
            diagnostics: None,
        };
        let rendered = evidence.render();
        assert!(rendered.starts_with("id=12\npid=34\nphase=Running\n"));
        assert!(rendered.contains(
            "frame=unknown\npaint_sequence=unknown\npositive=unknown\nnegative=unknown\n"
        ));
        assert!(rendered.contains("error=line one line two\n"));
        assert!(rendered.contains("replay_analysis_ready=true\nreplay_analysis_generation=9\n"));
        assert!(rendered.contains("painted_frame_digest="));
        assert!(rendered.contains("replay_track_left=1\nreplay_track_top=2\n"));
        assert!(rendered.contains("replay_scrubbing=true\nreplay_scrub_target=500\n"));
        assert!(rendered.contains("replay_cursor=500\nreplay_start=0\nreplay_end=1000\nreplay_playing=false\nreplay_in=100\nreplay_out=unknown\n"));
        assert!(rendered.contains("replay_seek_to_paint_ms=2.5\n"));
        assert!(rendered.ends_with("recording_phase=unknown\nrecording_finalized=unknown\nrecorded_events=unknown\nrecorded_triggers=unknown\npreview_fps=unknown\ndriver_to_worker_ms=unknown\n"));
    }
}
