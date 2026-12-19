use std::{fs::File, time::Duration};

use rerun::{RecordingStream, TextLog, ViewCoordinates};

use crate::cancellation::Cancellation;
use crate::files::{
    file_identity, hex_digest, verify_input_unchanged, verify_recording_completion_markers,
};
use crate::observation_scan::{BatchSummary, ScanVisitor, SensorInterval, ValidationCache};
use crate::scan_mcap_visiting;
use crate::{ScanContext, SensorRecord};

use super::BATCH_ROWS;
use super::coverage::{
    DisplayCoverage, MAX_DISPLAYED_EVENTS_PER_POLARITY, MAX_DISPLAYED_TRIGGER_EDGES, SourceSummary,
    coverage_duration_us, image_interval_us, source_statistics,
};
use super::display;
use super::kinematics;
use super::piezo::log_piezo_offline;
use super::roi;
use super::writer::{BlueprintState, ObservationWriter};

pub fn stream_source(
    input: &std::path::Path,
    rec: RecordingStream,
    coverage: DisplayCoverage,
) -> Result<SourceSummary, String> {
    stream_source_while(input, rec, coverage, || true)
}

pub(crate) fn stream_source_while(
    input: &std::path::Path,
    rec: RecordingStream,
    coverage: DisplayCoverage,
    viewer_alive: impl FnMut() -> bool,
) -> Result<SourceSummary, String> {
    stream_source_while_with_cancellation(input, rec, coverage, Cancellation::none(), viewer_alive)
}

struct ObservationVisitor<'a, F> {
    input: &'a std::path::Path,
    writer: &'a mut ObservationWriter,
    viewer_alive: F,
    remaining_before_owner_check: usize,
    cancellation: Cancellation<'a>,
}

impl<F: FnMut() -> bool> ScanVisitor for ObservationVisitor<'_, F> {
    fn record(&mut self, record: SensorRecord, context: ScanContext) -> Result<(), String> {
        if self.remaining_before_owner_check == 0 {
            self.checkpoint()?;
            self.remaining_before_owner_check = BATCH_ROWS;
        }
        self.remaining_before_owner_check -= 1;
        self.writer.receive(record, context)
    }

    fn interval(&self) -> Option<SensorInterval> {
        Some(SensorInterval {
            start_us: self.writer.coverage.start_us,
            end_us_exclusive: self.writer.coverage.end_us_exclusive,
        })
    }

    fn skipped(&mut self, summary: &BatchSummary) -> Result<(), String> {
        self.checkpoint()?;
        self.writer.skip(summary);
        Ok(())
    }

    fn checkpoint(&mut self) -> Result<(), String> {
        self.cancellation.check()?;
        verify_recording_completion_markers(self.input)?;
        if !(self.viewer_alive)() {
            return Err("The owning Rerun Viewer closed; source decoding stopped.".into());
        }
        Ok(())
    }

    fn check_cancelled(&self) -> Result<(), String> {
        self.cancellation.check()
    }
}

pub(super) fn stream_source_while_with_cancellation(
    input: &std::path::Path,
    rec: RecordingStream,
    coverage: DisplayCoverage,
    cancellation: Cancellation<'_>,
    viewer_alive: impl FnMut() -> bool,
) -> Result<SourceSummary, String> {
    let coverage = coverage.validate()?;
    verify_recording_completion_markers(input)?;
    let mut file =
        File::open(input).map_err(|error| format!("Cannot open original MCAP: {error}"))?;
    let identity = file_identity(
        &file
            .metadata()
            .map_err(|error| format!("Cannot inspect original MCAP: {error}"))?,
    );
    verify_input_unchanged(input, &file, &identity)?;
    let stats = source_statistics(input);
    let visual_duration_us = coverage_duration_us(coverage)
        .or_else(|| stats.as_ref().and_then(|value| value.duration_us))
        .unwrap_or(0);
    let events_total_estimate = stats.as_ref().map(|statistics| {
        statistics
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("events_total"))
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(statistics.event_upper_bound)
    });
    display::DescriptiveViews::configure(&rec)?;
    rec.log_static("events/raw", &ViewCoordinates::RDF())
        .map_err(|error| format!("Cannot set 3D space-time origin coordinates: {error}"))?;
    rec.log_static("events/raw/xy_time", &ViewCoordinates::RDF())
        .map_err(|error| format!("Cannot set 3D space-time view coordinates: {error}"))?;
    rec.log_static("recording/source", &TextLog::new(format!(
        "Original MCAP: {}\nViewer-owned incremental importer. No Capture preview stream or intermediate recording. Display interval [{}, {}), event stride {} per polarity. Stride 1 is exact selected coverage; larger strides sample uniformly across the whole interval, never an initial prefix. The default whole-recording stride increases above 256 when the validated event total would exceed the display capacity. Displayed rows are capped at {MAX_DISPLAYED_EVENTS_PER_POLARITY} events per polarity and {MAX_DISPLAYED_TRIGGER_EDGES} trigger edges; exceeding capacity fails visibly and requires a narrower interval or larger stride. ON is orange, OFF is cyan. Both views share absolute sensor_time in seconds and exact sensor_time_us. Raw 2D event plane trails the cursor over the last 50 ms within the sensor frame; the 3D space-time view uses RDF coordinates (+x right, +y down in sensor pixels, +z forward in milliseconds relative to the recording's first sensor timestamp) and defaults to a ±250 ms (500 ms total) cursor-centered slab with 100 ms sensor-frame rings and trigger planes. The activity map is log-scaled grayscale for display; exact per-window counts remain in events/inspection/counts. Inspection images use a bounded frame cadence so long recordings keep a bounded number of image chunks. The Viewer has a 512 MB display-memory limit and may evict older displayed data; the original source remains unchanged. Trigger records are never inferred or joined with events. Integrity is provisional until EOF. Acquisition completion is unknown until completion.pcapmsg is validated; a missing attachment remains legacy_unknown. Physical loading and calibration remain unknown unless present in the original record.", input.display(), coverage.start_us, coverage.end_us_exclusive, coverage.stride)))
        .map_err(|error| format!("Cannot log source provenance: {error}"))?;
    rec.log_static(
        "events/visuals/xy_time_status",
        &TextLog::new(
            "XY-time interpretation: RDF coordinates with +x right and +y down in sensor pixels (matching 2D sensor views) and +z forward in milliseconds relative to the recording's first sensor timestamp. ON is orange, OFF is cyan. Default view shows a cursor-centered ±250 ms (500 ms) sliding slab with 100 ms gray sensor-frame rings and yellow trigger planes at recorded trigger timestamps; widen VisibleTimeRanges in the Blueprint panel to view more of the interval. Trigger-aligned windows are a separate bounded montage under events/trigger_windows. This view is a derived display sample, not the primary event record.",
        ),
    )
    .map_err(|error| format!("Cannot describe raw XY-time view: {error}"))?;
    let roi_session = roi::RoiSession::new(
        coverage.roi,
        coverage.compare_roi,
        coverage.stride,
        coverage.start_us,
        coverage.end_us_exclusive,
        coverage.anchor_us,
        visual_duration_us,
        events_total_estimate,
    );
    let kinematics =
        kinematics::KinematicsSession::new(coverage.roi, visual_duration_us, events_total_estimate);
    let mut writer = ObservationWriter {
        rec,
        coverage,
        events: Vec::with_capacity(BATCH_ROWS),
        first_buffered_event_us: None,
        last_space_time_frame_us: None,
        last_space_time_transform_us: None,
        triggers: Vec::with_capacity(BATCH_ROWS),
        seen: 0,
        polarity_seen: [0; 2],
        polarity_displayed: [0; 2],
        polarity_buffered: [0; 2],
        displayed: 0,
        trigger_count: 0,
        triggers_displayed: 0,
        origin_us: None,
        last_us: None,
        geometry: None,
        blueprint: BlueprintState::Pending,
        sensor_timeline_logged: false,
        first_flushed: false,
        visual_duration_us,
        visuals: None,
        visuals_attempted: false,
        descriptive: display::DescriptiveViews::new(
            coverage,
            image_interval_us(visual_duration_us),
        ),
        roi_session,
        kinematics,
    };
    let mut validation = ValidationCache::new();
    let mut cache = validation.begin(identity.clone());
    let result = scan_mcap_visiting(
        &mut file,
        &mut ObservationVisitor {
            input,
            writer: &mut writer,
            viewer_alive,
            remaining_before_owner_check: 0,
            cancellation,
        },
        "observe",
        Some(&mut cache),
        cancellation,
    );
    writer.flush_events()?;
    writer.flush_triggers()?;
    let display_rec = writer.rec.clone();
    if writer.kinematics.finish(&display_rec)? {
        writer.sensor_timeline_logged = true;
    }
    if writer.roi_session.finish(&display_rec)? {
        writer.sensor_timeline_logged = true;
    }
    writer.descriptive.finish(&display_rec)?;
    if let Some(visuals) = writer.visuals.as_mut() {
        visuals.finish(&display_rec, writer.last_us, None)?;
    } else {
        display_rec
            .log_static(
                "events/visuals/status",
                &TextLog::new(
                    "UNAVAILABLE: sensor geometry was not available, so bounded neuromorphic images, surfaces, voxel views, maps and trigger windows were not produced. Raw coordinates, point views, counts and rates remain inspectable.",
                ),
            )
            .map_err(|error| format!("Cannot report unavailable visualization geometry: {error}"))?;
    }
    if result.is_ok() {
        match native_replay::read_piezo_timeline(input) {
            Ok(timeline) if !timeline.samples.is_empty() => {
                if let Err(error) = log_piezo_offline(&display_rec, &timeline) {
                    return Err(error.to_string());
                }
            }
            Ok(_) => {
                display_rec
                    .log_static(
                        "piezo/status",
                        &TextLog::new(
                            "No piezo samples recorded in this MCAP (/piezo/samples channel absent or empty).",
                        ),
                    )
                    .map_err(|error| format!("Cannot log piezo absence: {error}"))?;
            }
            Err(error) => {
                display_rec
                    .log_static(
                        "piezo/status",
                        &TextLog::new(format!("Piezo scan unavailable: {error}")),
                    )
                    .map_err(|error| format!("Cannot log piezo scan failure: {error}"))?;
            }
        }
    }
    if writer.sensor_timeline_logged && !writer.blueprint.is_sent() {
        writer
            .rec
            .flush_with_timeout(Duration::from_secs(5))
            .map_err(|error| format!("Cannot flush sensor timeline observations: {error}"))?;
    }
    writer.ensure_blueprint_sent(writer.sensor_timeline_logged)?;
    let confirmation = result.and_then(|scan| {
        verify_input_unchanged(input, &file, &identity)?;
        Ok(scan)
    });
    writer.rec.log_static("recording/inspection_reader", &TextLog::new(format!(
        "Full sequential MCAP traversal with bounded process-local validated batch summaries. {} out-of-interval batches reused provisionally after identity, position, kind, size and geometry checks; {} batches decoded. Reuse requires the complete source SHA-256 to match at EOF before integrity is confirmed. Every traversal checks available CRCs, schemas, provenance and completion. Cache holds at most 16384 batch summaries from one source and is discarded on failure. New importer processes begin uncached; no source index or sidecar is written.",
        cache.reused_batches, cache.decoded_batches
    ))).map_err(|error| format!("Cannot log inspection reader coverage: {error}"))?;
    let status = match &confirmation {
        Ok(scan) => {
            let geometry = scan.context.geometry.map_or_else(
                || "unknown".to_owned(),
                |geometry| format!("{}×{}", geometry.width, geometry.height),
            );
            format!(
                "Complete source scan. {} original events; {} displayed. {} recorded trigger edges; {} displayed. Trigger channel declared: {}. Geometry: {geometry}. Source SHA-256: {}. Original MCAP unchanged. Available CRCs checked; absent CRCs are not verification. {}",
                scan.stats.events.count,
                writer.displayed,
                scan.stats.triggers.count,
                writer.triggers_displayed,
                scan.context.trigger_channel_declared,
                hex_digest(&scan.source_sha256),
                scan.stats.recording_completion.description()
            )
        }
        Err(error) => format!(
            "INCOMPLETE: {error}. Source MCAP unchanged; partial observations are provisional."
        ),
    };
    writer
        .rec
        .log_static("recording/integrity", &TextLog::new(status))
        .map_err(|error| format!("Cannot log integrity state: {error}"))?;
    writer
        .rec
        .flush_with_timeout(Duration::from_secs(5))
        .map_err(|error| format!("Cannot flush observation completion: {error}"))?;
    if confirmation.is_ok() {
        cache.commit();
    }
    confirmation.map(|scan| SourceSummary {
        recording_completion_status: scan.stats.recording_completion.status(),
        events_seen: scan.stats.events.count,
        events_displayed: writer.displayed,
        triggers_seen: scan.stats.triggers.count,
        triggers_displayed: writer.triggers_displayed,
    })
}
