use flatbuffers::FlatBufferBuilder;
use native_stream_types::FrameGeometry;

use crate::message::Source;
use crate::reports::{
    AcquisitionReport, DerivedMcapReport, DiagnosticsReport, DisplayAdjustmentReport, PiezoReport,
    PreviewReport, RawEvidenceReport, RecordingReport, RepresentativeEventWindowReport,
    VisualizationReport,
};
use crate::{DeviceDescriptor, ProtocolError, envelope, message, wire};

pub fn encode_device_list(devices: &[DeviceDescriptor]) -> Result<Vec<u8>, ProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let devices = devices
        .iter()
        .map(|device| encode_device(&mut builder, device))
        .collect::<Vec<_>>();
    let devices = builder.create_vector(&devices);
    let list = wire::DeviceList::create(
        &mut builder,
        &wire::DeviceListArgs {
            devices: Some(devices),
        },
    );
    envelope::encode_packet_bounded(
        &mut builder,
        wire::Payload::DeviceList,
        list.as_union_value(),
    )
}

pub fn encode_session_ready(
    source: Source,
    device: Option<&DeviceDescriptor>,
    sensor_clock_us: u64,
) -> Result<Vec<u8>, ProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let device = device.map(|device| encode_device(&mut builder, device));
    let ready = wire::SessionReady::create(
        &mut builder,
        &wire::SessionReadyArgs {
            source: source.wire_source().into(),
            device,
            sensor_clock_us,
        },
    );
    envelope::encode_packet_bounded(
        &mut builder,
        wire::Payload::SessionReady,
        ready.as_union_value(),
    )
}

pub fn encode_session_error(category: &str, message: &str) -> Result<Vec<u8>, ProtocolError> {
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
    envelope::encode_packet_bounded(
        &mut builder,
        wire::Payload::SessionError,
        error.as_union_value(),
    )
}

pub fn encode_session_finished(
    total_events: u64,
    elapsed_seconds: f64,
    error: Option<&str>,
) -> Result<Vec<u8>, ProtocolError> {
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
    envelope::encode_packet_bounded(
        &mut builder,
        wire::Payload::SessionFinished,
        finished.as_union_value(),
    )
}

pub struct FramePacket<'a> {
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub sensor_clock_us: u64,
    pub pixels: &'a [u8],
}

pub fn encode_frame_packet(frame: &FramePacket<'_>) -> Result<Vec<u8>, ProtocolError> {
    let geometry = FrameGeometry::new(
        frame.width,
        frame.height,
        frame.sensor_width,
        frame.sensor_height,
    )
    .map_err(ProtocolError::InvalidFrameGeometry)?;
    geometry
        .validate_pixels(frame.pixels.len())
        .map_err(ProtocolError::InvalidFrameGeometry)?;
    message::validate_frame_pixels(frame.pixels)?;
    let mut builder = FlatBufferBuilder::new();
    let pixels = builder.create_vector(frame.pixels);
    let value = wire::Frame::create(
        &mut builder,
        &wire::FrameArgs {
            sequence: frame.sequence,
            width: geometry.width(),
            height: geometry.height(),
            sensor_width: geometry.sensor().width(),
            sensor_height: geometry.sensor().height(),
            sensor_clock_us: frame.sensor_clock_us,
            pixels: Some(pixels),
        },
    );
    envelope::encode_packet_bounded(&mut builder, wire::Payload::Frame, value.as_union_value())
}

pub fn encode_diagnostics(report: &DiagnosticsReport) -> Result<Vec<u8>, ProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let acquisition = encode_acquisition(&mut builder, &report.acquisition);
    let recording = encode_recording(&mut builder, &report.recording);
    let preview = encode_preview(&mut builder, &report.preview);
    let visualization = encode_visualization(&mut builder, &report.visualization);
    let piezo = encode_piezo(&mut builder, &report.piezo);
    let diagnostics = wire::Diagnostics::create(
        &mut builder,
        &wire::DiagnosticsArgs {
            acquisition: Some(acquisition),
            recording: Some(recording),
            preview: Some(preview),
            visualization: Some(visualization),
            session_generation: report.session_generation,
            diagnostic_sequence: report.diagnostic_sequence,
            piezo: Some(piezo),
        },
    );
    envelope::encode_packet_bounded(
        &mut builder,
        wire::Payload::Diagnostics,
        diagnostics.as_union_value(),
    )
}

fn encode_acquisition<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    report: &AcquisitionReport,
) -> flatbuffers::WIPOffset<wire::AcquisitionDiagnostics<'a>> {
    let representative_window = report
        .representative_window
        .as_ref()
        .map(|window| encode_representative_window(builder, window));
    wire::AcquisitionDiagnostics::create(
        builder,
        &wire::AcquisitionDiagnosticsArgs {
            sensor_clock_us: report.sensor_clock_us,
            total_events: report.total_events,
            positive_events: report.positive_events,
            negative_events: report.negative_events,
            total_rate_hz: report.total_rate_hz,
            positive_rate_hz: report.positive_rate_hz,
            negative_rate_hz: report.negative_rate_hz,
            backlog: report.backlog,
            dropped_packets: report.dropped_packets,
            dropped_packets_available: report.dropped_packets_available,
            delivery_latency_ms: report.delivery_latency_ms,
            driver_status_available: report.driver_status_available,
            representative_window,
        },
    )
}

fn encode_representative_window<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    window: &RepresentativeEventWindowReport,
) -> flatbuffers::WIPOffset<wire::RepresentativeEventWindow<'a>> {
    let buckets = window
        .buckets
        .iter()
        .map(|bucket| {
            wire::AcquisitionWindowBucket::create(
                builder,
                &wire::AcquisitionWindowBucketArgs {
                    start_us: bucket.start_us,
                    total_events: bucket.total_events,
                    positive_events: bucket.positive_events,
                    negative_events: bucket.negative_events,
                },
            )
        })
        .collect::<Vec<_>>();
    let buckets = builder.create_vector(&buckets);
    wire::RepresentativeEventWindow::create(
        builder,
        &wire::RepresentativeEventWindowArgs {
            bucket_duration_us: window.bucket_duration_us,
            window_duration_us: window.window_duration_us,
            total_events: window.total_events,
            positive_events: window.positive_events,
            negative_events: window.negative_events,
            total_rate_hz: window.total_rate_hz,
            positive_rate_hz: window.positive_rate_hz,
            negative_rate_hz: window.negative_rate_hz,
            buckets: Some(buckets),
        },
    )
}

fn encode_recording<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    report: &RecordingReport,
) -> flatbuffers::WIPOffset<wire::RecordingDiagnostics<'a>> {
    let raw_evidence = encode_raw_evidence(builder, &report.raw_evidence);
    let derived_mcap = encode_derived_mcap(builder, &report.derived_mcap);
    let path = report
        .path
        .as_deref()
        .map(|path| builder.create_string(path));
    let error = report
        .error
        .as_deref()
        .map(|message| builder.create_string(message));
    let error_category = report
        .error_category
        .as_deref()
        .map(|category| builder.create_string(category));
    wire::RecordingDiagnostics::create(
        builder,
        &wire::RecordingDiagnosticsArgs {
            phase: report.phase.into(),
            path,
            bytes_written: report.bytes_written,
            events_written: report.events_written,
            triggers_written: report.triggers_written,
            queue_bytes: report.queue_bytes,
            finalized: report.finalized,
            error,
            error_category,
            outcome: report.outcome.into(),
            raw_evidence: Some(raw_evidence),
            derived_mcap: Some(derived_mcap),
        },
    )
}

fn encode_raw_evidence<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    report: &RawEvidenceReport,
) -> flatbuffers::WIPOffset<wire::RawEvidenceDiagnostics<'a>> {
    let path = report
        .path
        .as_deref()
        .map(|path| builder.create_string(path));
    let error = report
        .error
        .as_deref()
        .map(|message| builder.create_string(message));
    let error_category = report
        .error_category
        .as_deref()
        .map(|category| builder.create_string(category));
    wire::RawEvidenceDiagnostics::create(
        builder,
        &wire::RawEvidenceDiagnosticsArgs {
            phase: report.phase.into(),
            path,
            bytes_written: report.bytes_written,
            blocks_written: report.blocks_written,
            blocks_admitted: report.blocks_admitted,
            finalized: report.finalized,
            error,
            error_category,
        },
    )
}

fn encode_derived_mcap<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    report: &DerivedMcapReport,
) -> flatbuffers::WIPOffset<wire::DerivedMcapDiagnostics<'a>> {
    let path = report
        .path
        .as_deref()
        .map(|path| builder.create_string(path));
    let error = report
        .error
        .as_deref()
        .map(|message| builder.create_string(message));
    let error_category = report
        .error_category
        .as_deref()
        .map(|category| builder.create_string(category));
    wire::DerivedMcapDiagnostics::create(
        builder,
        &wire::DerivedMcapDiagnosticsArgs {
            phase: report.phase.into(),
            path,
            events_written: report.events_written,
            triggers_written: report.triggers_written,
            bytes_written: report.bytes_written,
            queue_bytes: report.queue_bytes,
            queue_high_water_bytes: report.queue_high_water_bytes,
            live_failures: report.live_failures,
            admission_failures: report.admission_failures,
            recovery_attempts: report.recovery_attempts,
            derivation_elapsed_ms: report.derivation_elapsed_ms,
            finalized: report.finalized,
            error,
            error_category,
            piezo_samples_written: report.piezo_samples_written,
        },
    )
}

fn encode_preview<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    report: &PreviewReport,
) -> flatbuffers::WIPOffset<wire::PreviewDiagnostics<'a>> {
    let display_adjustment = report
        .display_adjustment
        .as_ref()
        .map(|value| encode_display_adjustment(builder, value));
    wire::PreviewDiagnostics::create(
        builder,
        &wire::PreviewDiagnosticsArgs {
            sequence: report.sequence,
            fps: report.fps,
            accumulation_ms: report.accumulation_ms,
            paused: report.paused,
            skipped_batches: report.skipped_batches,
            processing_ms: report.processing_ms,
            display_adjustment,
        },
    )
}

fn encode_display_adjustment<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    value: &DisplayAdjustmentReport,
) -> flatbuffers::WIPOffset<wire::DisplayAdjustmentDiagnostics<'a>> {
    wire::DisplayAdjustmentDiagnostics::create(
        builder,
        &wire::DisplayAdjustmentDiagnosticsArgs {
            applied_accumulation_ms: value.applied_accumulation_ms,
            mode: value.mode.into(),
            preset: value.preset.into(),
            reason: value.reason.into(),
            provenance: value.provenance.into(),
            observed_batches: value.observed_batches,
            median_events_per_us: value.median_events_per_us,
        },
    )
}

fn encode_visualization<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    report: &VisualizationReport,
) -> flatbuffers::WIPOffset<wire::VisualizationDiagnostics<'a>> {
    let error = report
        .error
        .as_deref()
        .map(|message| builder.create_string(message));
    wire::VisualizationDiagnostics::create(
        builder,
        &wire::VisualizationDiagnosticsArgs {
            phase: report.phase.into(),
            sampled_events: report.sampled_events,
            skipped_batches: report.skipped_batches,
            queue_bytes: report.queue_bytes,
            error,
        },
    )
}

fn encode_piezo<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    report: &PiezoReport,
) -> flatbuffers::WIPOffset<wire::PiezoReport<'a>> {
    let port = report
        .port
        .as_deref()
        .map(|port| builder.create_string(port));
    let message = report
        .message
        .as_deref()
        .map(|message| builder.create_string(message));
    wire::PiezoReport::create(
        builder,
        &wire::PiezoReportArgs {
            phase: report.phase.into(),
            port,
            message,
            samples_received: report.samples_received,
        },
    )
}

pub fn bounded_text(value: &str, limit: usize) -> String {
    let mut length = value.len().min(limit);
    while !value.is_char_boundary(length) {
        length -= 1;
    }
    match value.get(..length) {
        Some(prefix) => prefix.to_owned(),
        None => value.to_owned(),
    }
}

fn encode_device<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    device: &DeviceDescriptor,
) -> flatbuffers::WIPOffset<wire::Device<'a>> {
    let name = builder.create_string(&device.name);
    let serial = builder.create_string(&device.serial);
    let error = device
        .error
        .as_deref()
        .map(|message| builder.create_string(message));
    wire::Device::create(
        builder,
        &wire::DeviceArgs {
            name: Some(name),
            serial: Some(serial),
            width: device.width,
            height: device.height,
            error,
        },
    )
}
