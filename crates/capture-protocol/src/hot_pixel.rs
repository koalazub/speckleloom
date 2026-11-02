use flatbuffers::FlatBufferBuilder;
use native_stream_types::PixelMaskEncoding;

use crate::pixel_profile::{self, HotPixelProfileState};
use crate::{CommandKind, ProtocolError, wire};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HotPixelCandidateReport {
    pub x: u16,
    pub y: u16,
    pub event_count: u64,
    pub rate_hz: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotPixelBaselineReport {
    pub status: wire::HotPixelBaselineStatus,
    pub generation: u64,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub start_sensor_time_us: u64,
    pub end_sensor_time_us: u64,
    pub window_duration_us: u64,
    pub sampled_event_count: u64,
    pub median_rate_hz: f64,
    pub threshold_rate_hz: f64,
    pub candidate_count: u32,
    pub overflow_count: u32,
    pub candidates: Vec<HotPixelCandidateReport>,
    pub profile: HotPixelProfileState,
    pub pixel_mask: Vec<u64>,
}

pub fn encode_hot_pixel_baseline_command(
    kind: CommandKind,
    generation: u64,
) -> Result<Vec<u8>, ProtocolError> {
    if !matches!(
        kind,
        CommandKind::StartHotPixelBaseline | CommandKind::StopHotPixelBaseline
    ) || generation == 0
    {
        return Err(ProtocolError::InvalidHotPixelCommand);
    }
    let mut builder = FlatBufferBuilder::new();
    let command = wire::Command::create(
        &mut builder,
        &wire::CommandArgs {
            kind: kind.wire_kind(),
            path: None,
            accumulation_ms: 0,
            recording_context: None,
            baseline_generation: generation,
        },
    );
    Ok(crate::encode_packet(
        &mut builder,
        wire::Payload::Command,
        command.as_union_value(),
    ))
}

pub fn encode_hot_pixel_baseline_report(
    report: &HotPixelBaselineReport,
) -> Result<Vec<u8>, ProtocolError> {
    validate_hot_pixel_report(report)?;
    let mut builder = FlatBufferBuilder::new();
    let (mask_profile, detection_profile) =
        pixel_profile::build_profile_tables(&mut builder, report.profile)
            .map_err(|_| ProtocolError::InvalidHotPixelReport)?;
    let candidates = report
        .candidates
        .iter()
        .map(|candidate| {
            wire::HotPixelCandidate::create(
                &mut builder,
                &wire::HotPixelCandidateArgs {
                    x: candidate.x,
                    y: candidate.y,
                    event_count: candidate.event_count,
                    rate_hz: candidate.rate_hz,
                },
            )
        })
        .collect::<Vec<_>>();
    let candidates = builder.create_vector(&candidates);
    let pixel_mask = builder.create_vector(&report.pixel_mask);
    let value = wire::HotPixelBaselineReport::create(
        &mut builder,
        &wire::HotPixelBaselineReportArgs {
            status: report.status,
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
            candidates: Some(candidates),
            pixel_mask: Some(pixel_mask),
            mask_profile: Some(mask_profile),
            detection_profile: Some(detection_profile),
        },
    );
    crate::encode_packet_bounded(
        &mut builder,
        wire::Payload::HotPixelBaselineReport,
        value.as_union_value(),
    )
}

pub fn decode_hot_pixel_baseline_report(
    bytes: &[u8],
) -> Result<HotPixelBaselineReport, ProtocolError> {
    let envelope = crate::decode_envelope(bytes)?;
    if envelope.payload_type() != wire::Payload::HotPixelBaselineReport {
        return Err(ProtocolError::UnsupportedPayload(envelope.payload_type()));
    }
    let value = envelope
        .payload_as_hot_pixel_baseline_report()
        .ok_or(ProtocolError::UnknownUnion)?;
    let status = value.status();
    if status.variant_name().is_none() {
        return Err(ProtocolError::InvalidHotPixelReport);
    }
    let candidates = value
        .candidates()
        .ok_or(ProtocolError::InvalidHotPixelReport)?;
    let mut decoded = Vec::with_capacity(candidates.len());
    for candidate in candidates.iter() {
        decoded.push(HotPixelCandidateReport {
            x: candidate.x(),
            y: candidate.y(),
            event_count: candidate.event_count(),
            rate_hz: candidate.rate_hz(),
        });
    }
    let profile =
        pixel_profile::decode_profile_state(value.mask_profile(), value.detection_profile())
            .map_err(|_| ProtocolError::InvalidHotPixelReport)?;
    let pixel_mask = value
        .pixel_mask()
        .ok_or(ProtocolError::InvalidHotPixelReport)?
        .iter()
        .collect::<Vec<_>>();
    let report = HotPixelBaselineReport {
        status,
        generation: value.generation(),
        sensor_width: value.sensor_width(),
        sensor_height: value.sensor_height(),
        start_sensor_time_us: value.start_sensor_time_us(),
        end_sensor_time_us: value.end_sensor_time_us(),
        window_duration_us: value.window_duration_us(),
        sampled_event_count: value.sampled_event_count(),
        median_rate_hz: value.median_rate_hz(),
        threshold_rate_hz: value.threshold_rate_hz(),
        candidate_count: value.candidate_count(),
        overflow_count: value.overflow_count(),
        candidates: decoded,
        profile,
        pixel_mask,
    };
    validate_hot_pixel_report(&report)?;
    Ok(report)
}

fn validate_hot_pixel_report(report: &HotPixelBaselineReport) -> Result<(), ProtocolError> {
    if report.status.variant_name().is_none()
        || report.sensor_width == 0
        || report.sensor_height == 0
        || report.sensor_width > native_stream_types::MAX_NATIVE_PREVIEW_EDGE
        || report.sensor_height > native_stream_types::MAX_NATIVE_PREVIEW_EDGE
        || report.candidate_count as usize != report.candidates.len()
        || report.end_sensor_time_us < report.start_sensor_time_us
        || report.window_duration_us
            != report
                .end_sensor_time_us
                .saturating_sub(report.start_sensor_time_us)
        || !report.median_rate_hz.is_finite()
        || report.median_rate_hz < 0.0
        || !report.threshold_rate_hz.is_finite()
        || report.threshold_rate_hz < 0.0
    {
        return Err(ProtocolError::InvalidHotPixelReport);
    }
    if report.window_duration_us == 0 && !report.candidates.is_empty() {
        return Err(ProtocolError::InvalidHotPixelReport);
    }
    match report.profile {
        HotPixelProfileState::Legacy => {}
        HotPixelProfileState::Unsupported { mask, detection } => {
            if mask.support().is_supported()
                || !matches!(mask.encoding, PixelMaskEncoding::Unsupported)
                || detection.validate().is_err()
                || !report.pixel_mask.is_empty()
                || !report.candidates.is_empty()
                || report.candidate_count != 0
                || report.overflow_count != 0
            {
                return Err(ProtocolError::InvalidHotPixelReport);
            }
        }
        HotPixelProfileState::Active(profile) => {
            if profile.mask.validate().is_err()
                || profile.detection.validate().is_err()
                || profile.mask.sensor_width != report.sensor_width
                || profile.mask.sensor_height != report.sensor_height
                || pixel_profile::validate_mask_entries(profile.mask, &report.pixel_mask).is_err()
                || report.candidates.len() > profile.detection.candidate_limit
                || (!report.candidates.is_empty()
                    && report.sampled_event_count < profile.detection.minimum_events)
                || (report.overflow_count > 0
                    && report.candidates.len() != profile.detection.candidate_limit)
            {
                return Err(ProtocolError::InvalidHotPixelReport);
            }
            let expected_threshold =
                report.median_rate_hz * f64::from(profile.detection.median_multiplier);
            if (report.threshold_rate_hz - expected_threshold).abs()
                > expected_threshold.abs().max(1.0) * 1e-6
            {
                return Err(ProtocolError::InvalidHotPixelReport);
            }
        }
    }
    for candidate in &report.candidates {
        if u32::from(candidate.x) >= report.sensor_width
            || u32::from(candidate.y) >= report.sensor_height
            || candidate.event_count == 0
            || !candidate.rate_hz.is_finite()
            || candidate.rate_hz <= 0.0
        {
            return Err(ProtocolError::InvalidHotPixelReport);
        }
    }
    Ok(())
}
