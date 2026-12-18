use std::num::NonZeroU64;

use flatbuffers::FlatBufferBuilder;
use native_stream_types::{PREVIEW_SENSOR_BOUNDS, PixelMaskEncoding, SensorGeometry};

use crate::commands::{CommandKind, CommandSpec};
use crate::pixel_profile::{self, HotPixelProfileState};
use crate::{ProtocolError, envelope, wire};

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
    let generation = NonZeroU64::new(generation).ok_or(ProtocolError::InvalidHotPixelCommand)?;
    let spec = match kind {
        CommandKind::StartHotPixelBaseline => CommandSpec::StartHotPixelBaseline { generation },
        CommandKind::StopHotPixelBaseline => CommandSpec::StopHotPixelBaseline { generation },
        _ => return Err(ProtocolError::InvalidHotPixelCommand),
    };
    match crate::commands::encode_command_spec(&spec) {
        Ok(packet) => Ok(packet),
        Err(source) => Err(ProtocolError::InvalidHotPixelCommandEncoding(Box::new(
            source,
        ))),
    }
}

pub fn encode_hot_pixel_baseline_report(
    report: &HotPixelBaselineReport,
) -> Result<Vec<u8>, ProtocolError> {
    validate_hot_pixel_report(report)?;
    let mut builder = FlatBufferBuilder::new();
    let (mask_profile, detection_profile) =
        pixel_profile::build_profile_tables(&mut builder, report.profile).map_err(|error| {
            match error {
                pixel_profile::PixelProfileError::UnknownEncoding(error)
                | pixel_profile::PixelProfileError::UnknownSupport(error) => {
                    ProtocolError::UnknownEnum(error)
                }
                other => ProtocolError::HotPixelProfile(other),
            }
        })?;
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
            status: report.status.into(),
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
    envelope::encode_packet_bounded(
        &mut builder,
        wire::Payload::HotPixelBaselineReport,
        value.as_union_value(),
    )
}

pub fn decode_hot_pixel_baseline_report(
    bytes: &[u8],
) -> Result<HotPixelBaselineReport, ProtocolError> {
    let envelope = envelope::decode_envelope(bytes)?;
    if envelope.payload_type() != wire::Payload::HotPixelBaselineReport {
        return Err(ProtocolError::UnsupportedPayload(envelope.payload_type()));
    }
    let value = envelope
        .payload_as_hot_pixel_baseline_report()
        .ok_or(ProtocolError::UnknownUnion)?;
    let status = wire::HotPixelBaselineStatus::try_from(value.status())
        .map_err(ProtocolError::UnknownEnum)?;
    let candidates = value
        .candidates()
        .ok_or(ProtocolError::InvalidHotPixelReport)?;
    let decoded = candidates
        .iter()
        .map(|candidate| HotPixelCandidateReport {
            x: candidate.x(),
            y: candidate.y(),
            event_count: candidate.event_count(),
            rate_hz: candidate.rate_hz(),
        })
        .collect::<Vec<_>>();
    let profile =
        pixel_profile::decode_profile_state(value.mask_profile(), value.detection_profile())
            .map_err(|error| match error {
                pixel_profile::PixelProfileError::UnknownEncoding(error)
                | pixel_profile::PixelProfileError::UnknownSupport(error) => {
                    ProtocolError::UnknownEnum(error)
                }
                other => ProtocolError::HotPixelProfile(other),
            })?;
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
    let Ok(geometry) = SensorGeometry::new_bounded(
        report.sensor_width,
        report.sensor_height,
        PREVIEW_SENSOR_BOUNDS,
    ) else {
        return Err(ProtocolError::InvalidHotPixelReport);
    };
    if report.candidate_count as usize != report.candidates.len()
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
    pixel_profile::validate_profile_state(report.profile, true)
        .map_err(ProtocolError::HotPixelProfile)?;
    match report.profile {
        HotPixelProfileState::Legacy => {}
        HotPixelProfileState::Unsupported { mask, .. } => {
            if mask.support().is_supported()
                || !matches!(mask.encoding, PixelMaskEncoding::Unsupported)
                || !report.pixel_mask.is_empty()
                || !report.candidates.is_empty()
                || report.candidate_count != 0
                || report.overflow_count != 0
            {
                return Err(ProtocolError::InvalidHotPixelReport);
            }
        }
        HotPixelProfileState::Active(profile) => {
            if profile.mask.sensor_width != geometry.width()
                || profile.mask.sensor_height != geometry.height()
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
        if !geometry.contains(candidate.x, candidate.y)
            || candidate.event_count == 0
            || !candidate.rate_hz.is_finite()
            || candidate.rate_hz <= 0.0
        {
            return Err(ProtocolError::InvalidHotPixelReport);
        }
    }
    Ok(())
}
